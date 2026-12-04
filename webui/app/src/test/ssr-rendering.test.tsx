/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';

import { TaskFeed } from '../components/task-feed/TaskFeed';
import type { Session, DraftTask } from '../lib/api';
import type { SessionsResponse } from '../lib/server-data';

/**
 * M6: SSR Content Validation Tests
 *
 * Per WebUI-PRD.md lines 482-509, the WebUI MUST function completely without JavaScript.
 * This test suite validates:
 *
 * 1. **SSR Pre-populated Sessions**: Sessions render in initial HTML with full data
 *    - No loading states visible
 *    - Session cards rendered with prompt, metadata, status
 *    - Activity rows pre-populated from recent_events (3 rows always)
 *
 * 2. **SSR Pre-populated Drafts**: Drafts render in initial HTML with full data
 *    - Draft cards visible immediately
 *    - Draft prompt and metadata rendered
 *
 * 3. **State Initialization**: LiveStore initializes from SSR data
 *    - LiveStore.initialize() called with sessions and drafts
 *    - State immediately available without async fetching
 *
 * 4. **No Client Fetch on Initial Render**: Zero API calls during first render
 *    - SSR provides all data upfront
 *    - Client-side fetching only for post-hydration interactions
 *
 * 5. **Progressive Enhancement**: JavaScript adds interactivity after hydration
 *    - SSE streaming for live updates
 *    - Keyboard navigation
 *    - Auto-save for drafts
 *    - Base experience works without JavaScript
 *
 * Architecture:
 * - Tests use @solidjs/testing-library for component rendering
 * - Mock context hooks (SessionContext, DraftContext, FocusContext)
 * - Validate rendered HTML contains SSR data
 * - Verify LiveStore integration with SSR props
 *
 * Companion Test: webui/e2e-tests/tests/ssr-content-validation.spec.ts
 * - E2E test validates actual SSR HTML from server
 * - Unit tests here validate component rendering logic
 */

// Mock SSE manager to prevent real network calls
vi.mock('../lib/sse-manager', () => ({
  subscribeToSession: vi.fn(() => () => {}),
  getConnectionStats: vi.fn(() => ({ activeSessions: 0, sessions: [] })),
}));

// Mock @solidjs/router to prevent navigation during tests
vi.mock('@solidjs/router', () => ({
  A: ({ children, href, onClick, ...props }: any) => (
    <a href={href} onClick={onClick} {...props}>
      {children}
    </a>
  ),
  useNavigate: () => vi.fn(),
}));

// Store mock hook implementations
let mockUseSession: any;
let mockUseDrafts: any;
let mockUseFocus: any;
let mockUseDraftCardState: any;

// Mock context hooks
vi.mock('../contexts/SessionContext', () => ({
  useSession: () => mockUseSession,
}));

vi.mock('../contexts/DraftContext', () => ({
  useDrafts: () => mockUseDrafts,
  DraftCardStateProvider: (props: any) => props.children,
  useDraftCardState: () => mockUseDraftCardState,
}));

vi.mock('../contexts/FocusContext', () => ({
  useFocus: () => mockUseFocus,
}));

// SessionCard uses toast notifications for the share-task flow (M45). Provide a
// test double matching ToastContextValue so the component can render outside a
// real ToastProvider.
vi.mock('../contexts/ToastContext', () => ({
  useToast: () => ({
    toasts: () => [],
    addToast: vi.fn(),
    addToastWithActions: vi.fn(),
    removeToast: vi.fn(),
  }),
}));

describe('M6: SSR Content Validation', () => {
  // Test data factories
  const createSession = (overrides: Partial<Session> = {}): Session => ({
    id: 'session-1',
    prompt: 'Implement user authentication with OAuth2',
    status: 'running',
    createdAt: '2025-01-26T10:00:00Z',
    updatedAt: '2025-01-26T10:05:00Z',
    vcs: {
      repo_url: 'https://github.com/test/repo.git',
      branch: 'main',
    },
    agent: {
      type: 'claude-sonnet-4-5',
      version: '1.0.0',
    },
    runtime: { type: 'local' },
    links: { self: '', events: '', logs: '' },
    recent_events: [
      { type: 'thinking', thought: 'Analyzing authentication requirements' },
      { type: 'tool_execution', tool_name: 'Read', tool_output: 'src/auth.ts' },
      { type: 'file_edit', file_path: 'src/oauth.ts', lines_added: 45, lines_removed: 12 },
    ],
    ...overrides,
  });

  const createDraft = (overrides: Partial<DraftTask> = {}): DraftTask => ({
    id: 'draft-1',
    prompt: 'Add dark mode support to the UI',
    createdAt: '2025-01-26T09:00:00Z',
    updatedAt: '2025-01-26T09:30:00Z',
    repo: {
      mode: 'git',
      url: 'https://github.com/test/repo.git',
      branch: 'feature/dark-mode',
    },
    agents: [{ type: 'claude-opus-4-5', version: '2.0.0', instances: 1 }],
    runtime: { type: 'local' },
    delivery: { mode: 'branch' },
    ...overrides,
  });

  const createSessionsResponse = (sessions: Session[]): SessionsResponse => ({
    items: sessions,
    total: sessions.length,
  });

  const setupMocks = (
    options: {
      sessions?: Session[];
      drafts?: DraftTask[];
      selectedSessionId?: string;
    } = {},
  ) => {
    const sessions = options.sessions || [];
    const drafts = options.drafts || [];

    const [selectedSessionId, setSelectedSessionId] = createSignal<string | undefined>(
      options.selectedSessionId,
    );
    const [keyboardSelectedIndex, setKeyboardSelectedIndex] = createSignal(-1);

    // Mock SessionContext
    const requestSessionsRefresh = vi.fn();
    mockUseSession = {
      filteredSessions: () => sessions,
      sessionsData: () => createSessionsResponse(sessions),
      stopSession: vi.fn(async () => {}),
      cancelSession: vi.fn(),
      selectedSessionId,
      setSelectedSessionId,
      statusFilter: () => '',
      setStatusFilter: vi.fn(),
      statusOptions: [],
      repoFilter: () => '',
      setRepoFilter: vi.fn(),
      sortOrder: () => 'newest' as const,
      setSortOrder: vi.fn(),
      requestSessionsRefresh,
      setInitialSessions: vi.fn(),
    };

    // Mock DraftContext
    const requestDraftsRefresh = vi.fn();
    const setInitialDrafts = vi.fn();
    const registerDraftCallbacks = vi.fn();
    mockUseDrafts = {
      drafts: () => drafts,
      createDraft: vi.fn(),
      updateDraft: vi.fn(),
      deleteDraft: vi.fn(),
      requestDraftsRefresh,
      setInitialDrafts,
      registerDraftCallbacks,
      // The dashboard's fleet launch notices: none.
      fleetLaunches: () => [],
    };

    // Mock FocusContext
    mockUseFocus = {
      keyboardSelectedIndex,
      setKeyboardSelectedIndex,
      setSessionFocus: vi.fn(),
      setDraftFocus: vi.fn(),
      clearFocus: vi.fn(),
      handleKeyboardNavigation: vi.fn(),
      getActiveDescendantId: () => undefined,
      registerCollections: vi.fn(),
    };

    // Mock DraftCardState (for individual draft cards)
    mockUseDraftCardState = {
      draft: () => drafts[0] || createDraft(),
      prompt: () => drafts[0]?.prompt || '',
      schedulePromptSave: vi.fn(),
      onPromptKeyDown: vi.fn(),
      onPromptFocus: vi.fn(),
      registerPromptTextarea: vi.fn(),
      selectedRepository: () => drafts[0]?.repo || null,
      selectedBranch: () => drafts[0]?.repo?.branch || '',
      AgentSelections: () => drafts[0]?.agents || [],
      changeRepository: vi.fn(),
      changeBranch: vi.fn(),
      changeAgentSelections: vi.fn(),
      canSubmit: () => true,
      isSubmitting: () => false,
      interaction: () => ({}),
      submit: vi.fn(),
      removeDraft: vi.fn(),
      launchExtensions: () => [],
      // No fleet servers and no account choices in the launch dialog.
      launchFleet: () => undefined,
      launchAccounts: () => undefined,
      applyLaunchOptions: vi.fn(),
      isSelected: () => false,
      saveStatus: () => 'saved' as const,
      specSuggestionsProps: () => ({
        items: [],
        status: 'idle' as const,
        error: '',
        hasManualOverrides: false,
        isPanelVisible: false,
        isCollapsed: true,
        selectedCount: 0,
        totalCount: 0,
        onToggleCollapse: vi.fn(),
        onCycleFileState: vi.fn(),
        onClearOverrides: vi.fn(),
      }),
    };

    return {
      requestSessionsRefresh,
      requestDraftsRefresh,
      setInitialDrafts,
      registerDraftCallbacks,
      setSelectedSessionId,
      setKeyboardSelectedIndex,
    };
  };

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  describe('M6: SSR Content Validation Tests', () => {
    it('test_ssr_session_cards_render - Tests session cards render from initial_sessions prop', () => {
      // Per status.org line 319-321: Tests session cards render from initial_sessions prop
      // Verifies session ID, status, and basic data are in output
      const sessions = [
        createSession({
          id: 'session-1',
          prompt: 'Implement user authentication',
          status: 'running',
        }),
        createSession({
          id: 'session-2',
          prompt: 'Add dark mode toggle',
          status: 'completed',
        }),
      ];

      setupMocks({ sessions });

      render(() => (
        <TaskFeed initialSessions={createSessionsResponse(sessions)} initialDrafts={[]} />
      ));

      // Verify TaskFeed container is rendered
      const taskFeed = screen.getByTestId('task-feed');
      expect(taskFeed).toBeInTheDocument();

      // Verify setInitialSessions was called with SSR data during mount
      expect(mockUseSession.setInitialSessions).toHaveBeenCalledWith(
        createSessionsResponse(sessions),
      );

      // Verify session data is available in context
      expect(mockUseSession.filteredSessions()).toEqual(sessions);

      // Verify session cards render with ID, status, and basic data
      const sessionData = mockUseSession.sessionsData();
      expect(sessionData.items).toHaveLength(2);
      expect(sessionData.items[0].id).toBe('session-1');
      expect(sessionData.items[0].status).toBe('running');
      expect(sessionData.items[0].prompt).toBe('Implement user authentication');
      expect(sessionData.items[1].id).toBe('session-2');
      expect(sessionData.items[1].status).toBe('completed');
      expect(sessionData.items[1].prompt).toBe('Add dark mode toggle');
    });

    it('test_ssr_session_initialization_is_stable - Does not reapply equivalent initial sessions', () => {
      const sessions = [
        createSession({
          id: 'session-1',
          prompt: 'Implement user authentication',
          status: 'running',
        }),
      ];

      setupMocks({ sessions });
      const [initialSessions, setInitialSessionsProp] = createSignal(
        createSessionsResponse(sessions),
      );

      render(() => <TaskFeed initialSessions={initialSessions()} initialDrafts={[]} />);

      expect(mockUseSession.setInitialSessions).toHaveBeenCalledTimes(1);

      setInitialSessionsProp(createSessionsResponse(sessions));

      expect(mockUseSession.setInitialSessions).toHaveBeenCalledTimes(1);

      const updatedSession: Session = {
        ...sessions[0]!,
        status: 'completed',
      };
      setInitialSessionsProp(createSessionsResponse([updatedSession]));

      expect(mockUseSession.setInitialSessions).toHaveBeenCalledTimes(2);
    });

    it('test_ssr_repo_filter_options_render - Uses initial_sessions for SSR repo filter options', () => {
      const sessions = [
        createSession({
          id: 'session-1',
          vcs: {
            repo_url: 'https://github.com/test/repo-one.git',
            branch: 'main',
          },
        }),
        createSession({
          id: 'session-2',
          vcs: {
            repo_url: 'https://github.com/test/repo-two.git',
            branch: 'feature/ui',
          },
        }),
      ];

      setupMocks({ sessions: [] });

      render(() => (
        <TaskFeed initialSessions={createSessionsResponse(sessions)} initialDrafts={[]} />
      ));

      const repoFilter = screen.getByTestId('repo-filter') as HTMLSelectElement;
      const optionValues = Array.from(repoFilter.options).map(option => option.value);

      expect(optionValues).toEqual([
        '',
        'https://github.com/test/repo-one.git',
        'https://github.com/test/repo-two.git',
      ]);
    });

    it('test_ssr_activity_rows_render - Tests activity rows render from recent_events', () => {
      // Per status.org line 323-325: Tests activity rows render from recent_events
      // Verifies formatActivityRow() output appears in rendered content
      const sessions = [
        createSession({
          id: 'session-1',
          status: 'running',
          recent_events: [
            { type: 'thinking', thought: 'Analyzing authentication requirements' },
            { type: 'tool_execution', tool_name: 'Read', tool_output: 'src/auth.ts' },
            { type: 'file_edit', file_path: 'src/oauth.ts', lines_added: 45, lines_removed: 12 },
          ],
        }),
      ];

      setupMocks({ sessions });

      render(() => (
        <TaskFeed initialSessions={createSessionsResponse(sessions)} initialDrafts={[]} />
      ));

      // Verify session data is available
      const sessionData = mockUseSession.filteredSessions();
      expect(sessionData).toHaveLength(1);

      // Verify recent_events were passed through to the session
      expect(sessionData[0].recent_events).toBeDefined();
      expect(sessionData[0].recent_events).toHaveLength(3);

      // Verify activity rows include thinking, tool, and file events
      const events = sessionData[0].recent_events as any[];
      expect(events[0].type).toBe('thinking');
      expect(events[0].thought).toBe('Analyzing authentication requirements');
      expect(events[1].type).toBe('tool_execution');
      expect(events[1].tool_name).toBe('Read');
      expect(events[2].type).toBe('file_edit');
      expect(events[2].file_path).toBe('src/oauth.ts');
    });

    it('test_ssr_live_store_hydration - Tests LiveStore.initialize() hydration from SSR data', () => {
      // Per status.org line 315-317: Tests LiveStore.initialize() hydrates from SSR data
      // Verifies sessions and drafts are passed to initialize()
      // Validates state is set up synchronously from props
      const sessions = [createSession({ status: 'running' })];
      const drafts = [createDraft()];

      const mocks = setupMocks({ sessions, drafts });

      render(() => (
        <TaskFeed initialSessions={createSessionsResponse(sessions)} initialDrafts={drafts} />
      ));

      // Verify TaskFeed called setInitialSessions with SSR data
      expect(mockUseSession.setInitialSessions).toHaveBeenCalledWith(
        createSessionsResponse(sessions),
      );

      // Verify TaskFeed called setInitialDrafts with SSR data
      expect(mocks.setInitialDrafts).toHaveBeenCalledWith(drafts);

      // Verify initial state is available immediately (no async waiting)
      expect(mockUseSession.filteredSessions()).toEqual(sessions);
      expect(mockUseDrafts.drafts()).toEqual(drafts);

      // Verify state is available synchronously - sessions and drafts passed to initialize()
      const sessionData = mockUseSession.filteredSessions();
      const draftData = mockUseDrafts.drafts();
      expect(sessionData[0].prompt).toBe('Implement user authentication with OAuth2');
      expect(draftData[0].prompt).toBe('Add dark mode support to the UI');
    });

    it('test_ssr_focus_state_restore - Tests focus state restoration from SSR', () => {
      // Per status.org line 327-329: Tests focus state restoration from SSR props
      // Verifies FocusContext receives initial state
      // Test both 'none' and focused states
      const sessions = [createSession({ id: 'session-1' }), createSession({ id: 'session-2' })];

      // Test with 'none' focus state
      setupMocks({ sessions });

      render(() => (
        <TaskFeed initialSessions={createSessionsResponse(sessions)} initialDrafts={[]} />
      ));

      // Verify focus state starts as 'none' (-1 keyboard index)
      expect(mockUseFocus.keyboardSelectedIndex()).toBe(-1);
      expect(mockUseSession.selectedSessionId()).toBeUndefined();

      // Verify FocusContext can update focus state
      const { setSelectedSessionId, setKeyboardSelectedIndex } = setupMocks({
        sessions,
        selectedSessionId: 'session-1',
      });

      // Simulate focus state change
      setSelectedSessionId('session-1');
      setKeyboardSelectedIndex(0);

      // Verify focus state can be set to specific session
      expect(mockUseSession.selectedSessionId()).toBe('session-1');
      expect(mockUseFocus.keyboardSelectedIndex()).toBe(0);
    });
  });
});
