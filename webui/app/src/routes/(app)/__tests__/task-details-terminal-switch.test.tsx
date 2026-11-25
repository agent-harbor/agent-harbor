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

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { JSX } from 'solid-js';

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
  // The workspace switcher's counters: none here (WSIX-AREQ2 shows no counts).
  getWorkspaceIndex: vi.fn(() => Promise.reject(new Error('no workspace index'))),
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

// The card's bottom row as the page fills it (the view switch, the spend and the
// context), and its text area unless collapsed (the Terminal view).
vi.mock('../../../components/task-details/InstructionsCard', () => ({
  InstructionsCard: (props: {
    collapsed?: boolean;
    leading?: JSX.Element;
    trailing?: JSX.Element;
    composerControls?: JSX.Element;
    collapsedControls?: JSX.Element;
  }) => (
    <div data-testid="instructions-card" data-collapsed={props.collapsed ? '' : undefined}>
      {!props.collapsed ? <textarea data-testid="instructions-input" /> : null}
      <div data-testid="instructions-bottom-row">
        {props.leading}
        {props.trailing}
        {!props.collapsed ? props.composerControls : props.collapsedControls}
      </div>
    </div>
  ),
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
  SessionBreadcrumbs: (props: { currentSessionId: string; trailing?: unknown }) => (
    <div data-testid="session-breadcrumbs">
      current:{props.currentSessionId}
      {props.trailing as never}
    </div>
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

// The real ActivityFeed pulls the SSE manager; stub it to a marker so the
// switch is easy to observe. (The real timeline is covered by its own tests.)
vi.mock('../../../components/task-details/ActivityFeed', () => ({
  ActivityFeed: (props: { sessionId: string }) => (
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
// Counts the sockets the page opens, so a test can see whether switching views
// opens a new one (TDP-AREQ11: it must not).
const fakeSockets: FakeWebSocket[] = [];
class FakeWebSocket {
  closed = false;
  constructor(public url: string) {
    fakeSockets.push(this);
  }
  addEventListener(): void {}
  send(): void {}
  close(): void {
    this.closed = true;
  }
}

describe('M8 center-panel Activity ⇄ Terminal switch', () => {
  beforeEach(() => {
    for (const fn of Object.values(apiClientMock)) {
      fn.mockReset();
    }
    navigateMock.mockReset();
    terminalWriteMock.mockReset();
    fakeSockets.length = 0;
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
    // TDP-AREQ11: the Activity view stays mounted behind it, hidden and inert.
    expect(screen.getByTestId('center-view-activity-host').hasAttribute('inert')).toBe(true);
    expect(screen.getByTestId('center-view-tab-terminal').getAttribute('aria-selected')).toBe(
      'true',
    );
    // TDP-AREQ16: opening on the terminal leaves the files sidebar as the viewer has it.
    expect(screen.queryByTestId('task-details-files-panel')).not.toBeNull();
    // The real terminal panel (xterm mounted) is present and interactive
    // (running session => not observer/read-only).
    const panel = screen.getByTestId('terminal-panel');
    expect(panel.getAttribute('data-readonly')).toBe('false');
    expect(apiClientMock.getSessionTerminalWsUrl).toHaveBeenCalledWith('implementation-session', {
      observer: false,
    });

    // Switch to Activity.
    fireEvent.click(screen.getByTestId('center-view-tab-activity'));
    await waitFor(() =>
      expect(screen.getByTestId('center-view-activity-host').hasAttribute('inert')).toBe(false),
    );
    expect(screen.getByTestId('center-view-terminal').hasAttribute('inert')).toBe(true);

    // And back to Terminal.
    fireEvent.click(screen.getByTestId('center-view-tab-terminal'));
    await waitFor(() => expect(screen.queryByTestId('center-view-terminal')).not.toBeNull());
  });

  // PLB-AREQ7: a machine that never answers the relayed panels does not hold the page.
  // The files and the snapshots never resolve; the header and the terminal still show.
  it('plb_areq7_a_machine_that_never_answers_does_not_hold_the_page', async () => {
    apiClientMock.listSessionFiles.mockReturnValue(new Promise(() => {}));
    apiClientMock.listSessionFsSnapshots.mockReturnValue(new Promise(() => {}));

    render(() => <TaskDetailsPage />);

    await waitFor(() => expect(screen.queryByTestId('center-view-terminal')).not.toBeNull());
    expect(screen.queryByTestId('task-details-header')).not.toBeNull();
  });

  // TDP-AREQ11: switching Activity and Terminal shows one and hides the other;
  // nothing is recreated. The operator: "Switching between activity and
  // terminal should also be instant (hide and show DOM elements instead of
  // recreating them)."
  it('tdp_areq11_toggle_keeps_xterm_and_socket', async () => {
    render(() => <TaskDetailsPage />);
    await waitFor(() => expect(screen.queryByTestId('terminal-panel')).not.toBeNull());

    const terminalPanel = screen.getByTestId('terminal-panel');
    const terminalHost = screen.getByTestId('center-view-terminal');
    const timeline = screen.getByTestId('activity-timeline');
    // The panel loads xterm.js asynchronously, then opens its socket.
    await waitFor(() => expect(fakeSockets).toHaveLength(1));

    for (let round = 0; round < 3; round++) {
      fireEvent.click(screen.getByTestId('center-view-tab-activity'));
      await waitFor(() => expect(terminalHost.hasAttribute('inert')).toBe(true));
      fireEvent.click(screen.getByTestId('center-view-tab-terminal'));
      await waitFor(() => expect(terminalHost.hasAttribute('inert')).toBe(false));
    }

    // The very same DOM nodes: hidden and shown, never rebuilt.
    expect(screen.getByTestId('terminal-panel')).toBe(terminalPanel);
    expect(screen.getByTestId('center-view-terminal')).toBe(terminalHost);
    expect(screen.getByTestId('activity-timeline')).toBe(timeline);
    // One socket for the whole sequence, still open; one xterm instance.
    expect(fakeSockets).toHaveLength(1);
    expect(fakeSockets[0]!.closed).toBe(false);
  });

  // TDP-AREQ2, TDP-AREQ5, TDP-AREQ8 and TDP-AREQ9 (redesign of 2026-11-18): one row
  // of controls in the top bar, the priority as a light before the breadcrumb, the
  // search / share / IDE icons before the files toggle, and the informational chips
  // in the page status bar at the bottom, never in the top bar.
  it('tdp_areq2_header_is_one_control_row_and_the_info_lives_in_the_status_bar', async () => {
    // A plan, so the header shows its progress pie.
    apiClientMock.getTaskMilestones.mockResolvedValue({
      taskId: 'task-loop-1',
      pendingFeedback: [],
      files: [
        {
          path: 'specs/plan.milestones.org',
          title: 'Plan',
          status: 'in_progress',
          milestones: [
            {
              id: 'm1',
              title: 'First',
              status: 'completed',
              deliverables: { done: 1, total: 1 },
              verifications: { passing: 0, failing: 0, pending: 0 },
            },
            {
              id: 'm2',
              title: 'Second',
              status: 'in_progress',
              deliverables: { done: 0, total: 1 },
              verifications: { passing: 0, failing: 0, pending: 0 },
            },
          ],
          summary: { totalMilestones: 2, completedMilestones: 1, progressPercent: 50 },
        },
      ],
    });
    render(() => <TaskDetailsPage />);
    await waitFor(() => expect(screen.queryByTestId('center-view-terminal')).not.toBeNull());

    const header = screen.getByTestId('task-details-header');
    const main = within(header).getByTestId('task-details-header-main');
    const controls = within(header).getByTestId('task-details-header-controls');
    await waitFor(() => expect(within(main).queryByTestId('breadcrumb-progress')).not.toBeNull());

    // The row, in order: sidebar toggle, menu, the workspace switcher, then
    // title › progress pie › priority (the operator, 2026-11-24: "We can also
    // move the title before the progress bar circle and the priority setter."),
    // the crumb icons ending in the IDE icon, the search, the files toggle.
    const order = [
      within(main).getByTestId('task-details-left-sidebar-toggle'),
      within(main).getByRole('button', { name: 'Menu' }),
      within(main).getByTestId('workspace-switcher'),
      within(main).getByTestId('session-breadcrumbs'),
      within(main).getByTestId('breadcrumb-progress'),
      within(main).getByTestId('priority-light'),
      within(main).getByTestId('open-ide-desktop-actions'),
      within(controls).getByTestId('semantic-search-toggle'),
      within(main).getByTestId('task-details-right-sidebar-toggle'),
    ];
    for (let i = 0; i < order.length - 1; i++) {
      expect(
        order[i]!.compareDocumentPosition(order[i + 1]!) & Node.DOCUMENT_POSITION_FOLLOWING,
        `element ${i} precedes element ${i + 1}`,
      ).toBeTruthy();
    }

    // One breadcrumb on the page; no second info row in the header.
    expect(screen.getAllByTestId('session-breadcrumbs')).toHaveLength(1);
    expect(screen.queryByTestId('task-details-header-info')).toBeNull();
    // The informational chips are in the status bar, below the page, not in the header.
    const status = screen.getByTestId('task-details-status-bar');
    expect(header.contains(status)).toBe(false);
    // No agent chip: the chat's avatars say who runs it.
    expect(screen.queryByTestId('task-details-agent-badge')).toBeNull();
    // The view switch is the instructions card's bottom row's (no line of its
    // own above the timeline); the downloads are in the Share popup.
    expect(screen.queryByTestId('center-view-bar')).toBeNull();
    const row = screen.getByTestId('instructions-bottom-row');
    expect(within(row).getByTestId('center-view-tabs')).toBeTruthy();
    expect(screen.queryByTestId('conversation-export-actions')).toBeNull();
    fireEvent.click(await within(header).findByTestId('share-button'));
    const menu = within(header).getByTestId('share-menu');
    expect(within(menu).getByTestId('conversation-export-actions')).toBeTruthy();
    // The priority is the breadcrumb's light alone: no select in the status bar.
    expect(within(status).queryByTestId('priority-control')).toBeNull();
    expect(screen.queryByTestId('priority-chip')).toBeNull();
  });

  // The view switch's third option and the downloads that follow the view
  // (operator, 2026-11-18): Markdown / HTML in Activity, the terminal's text in Terminal.
  it('the_view_switch_offers_llm_traffic_and_the_downloads_follow_the_view', async () => {
    window.localStorage.setItem('ah.taskDetails.centerView', 'activity');
    render(() => <TaskDetailsPage />);
    await waitFor(() => expect(screen.queryByTestId('activity-timeline')).not.toBeNull());
    const row = screen.getByTestId('instructions-bottom-row');
    expect(within(row).getByTestId('center-view-tab-raw-llm')).toBeTruthy();
    // The downloads: the Share popup's Download section.
    fireEvent.click(await screen.findByTestId('share-button'));
    const menu = screen.getByTestId('share-downloads');
    expect(within(menu).getByTestId('export-markdown-button')).toBeTruthy();
    expect(within(menu).getByTestId('export-html-button')).toBeTruthy();
    expect(within(menu).queryByTestId('export-txt-button')).toBeNull();

    fireEvent.click(screen.getByTestId('center-view-tab-terminal'));
    await waitFor(() => expect(within(menu).queryByTestId('export-txt-button')).not.toBeNull());
    expect(within(menu).queryByTestId('export-markdown-button')).toBeNull();
    expect(within(menu).queryByTestId('export-html-button')).toBeNull();
  });

  it('tdp_areq6_portal_and_account_limits_are_not_controls_of_the_task_page_header', async () => {
    render(() => <TaskDetailsPage />);
    await waitFor(() => expect(screen.queryByTestId('task-details-header')).not.toBeNull());
    const header = screen.getByTestId('task-details-header');
    for (const name of ['Portal', 'Account limits', 'Analytics', 'Settings']) {
      expect(within(header).queryByRole('link', { name }), name).toBeNull();
    }
    // They are in the menu, which is closed until opened.
    expect(within(header).getByRole('button', { name: 'Menu' }).getAttribute('aria-expanded')).toBe(
      'false',
    );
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
    expect(toggle.getAttribute('aria-checked')).toBe('false');

    fireEvent.click(toggle);
    await waitFor(() =>
      expect(screen.getByTestId('terminal-panel').getAttribute('data-readonly')).toBe('true'),
    );
    expect(toggle.getAttribute('aria-checked')).toBe('true');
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

    // Switch to Terminal: the center sizes itself to the agent's fixed 80x24
    // grid. The files sidebar stays as it is (TDP-AREQ16).
    fireEvent.click(screen.getByTestId('center-view-tab-terminal'));

    await waitFor(() => expect(screen.queryByTestId('center-view-terminal')).not.toBeNull());
    expect(screen.queryByTestId('task-details-files-panel')).not.toBeNull();

    const terminalHost = screen.getByTestId('center-view-terminal');
    expect(terminalHost.getAttribute('data-terminal-grid-cols')).toBe('80');
    expect(terminalHost.getAttribute('data-terminal-grid-rows')).toBe('24');
    // TDP-AREQ10: the pane takes its column's place and declares no minimum width
    // (it used to demand the grid's 656px, which pushed it past the column when a
    // sidebar opened and hid part of the terminal); the panel fits the grid inside.
    expect(terminalHost.getAttribute('style') ?? '').not.toContain('min-width');
    expect(terminalHost.className).toContain('min-w-0');

    // The agent PTY is never resized to fit the browser: switching views sends
    // no keystroke/resize (no WebSocket opened in jsdom; nothing written back).
    expect(terminalWriteMock).not.toHaveBeenCalled();

    // Switch back to Activity: the files sidebar was never closed by the switch.
    fireEvent.click(screen.getByTestId('center-view-tab-activity'));
    await waitFor(() => expect(screen.queryByTestId('task-details-files-panel')).not.toBeNull());
  });

  // TDP-AREQ4 with the operator's bottom row (2026-11-19): the third-party agent's
  // native TUI has its own input box, so in the Terminal view the Instructions Card
  // collapses to its bottom row (the view switch, the spend, the context); the
  // card stays mounted (a half-typed instruction survives a tab switch).
  it('tdp_areq4_instructions_card_collapses_to_its_bottom_row_in_terminal_view', async () => {
    render(() => <TaskDetailsPage />);
    await waitFor(() => expect(screen.queryByTestId('center-view-terminal')).not.toBeNull());

    const host = () => screen.getByTestId('instructions-card-host');
    const card = within(host()).getByTestId('instructions-card');
    expect(host().hasAttribute('data-collapsed')).toBe(true);
    expect(card.hasAttribute('data-collapsed')).toBe(true);
    expect(within(host()).queryByTestId('instructions-input')).toBeNull();
    expect(within(host()).getByTestId('center-view-tabs')).toBeTruthy();
    // R26: the page root says which view is shown, so infinite animations can stop.
    expect(screen.getByTestId('task-details').getAttribute('data-center-view')).toBe('terminal');

    fireEvent.click(screen.getByTestId('center-view-tab-activity'));
    await waitFor(() => expect(screen.queryByTestId('activity-timeline')).not.toBeNull());
    expect(host().hasAttribute('data-collapsed')).toBe(false);
    expect(screen.getByTestId('task-details').getAttribute('data-center-view')).toBe('activity');
    expect(within(host()).getByTestId('instructions-input')).toBeTruthy();
    // The same card instance is still there: nothing was recreated.
    expect(within(host()).getByTestId('instructions-card')).toBe(card);

    fireEvent.click(screen.getByTestId('center-view-tab-terminal'));
    await waitFor(() => expect(host().hasAttribute('data-collapsed')).toBe(true));
  });
});
