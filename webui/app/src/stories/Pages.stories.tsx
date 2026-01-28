/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for full page layouts.
 *
 * These stories render complete page compositions including Navbar, Footer,
 * and main content areas to demonstrate how the UI looks as a whole.
 *
 * Each story provides:
 * - Full viewport layout (fullscreen parameter)
 * - Mock data for sessions and drafts
 * - Minimal context providers via decorators
 *
 * Because full pages depend on multiple contexts (Router, DraftContext,
 * SessionContext, FocusContext, BreadcrumbContext), we use presentational
 * view components (SessionCardView, DraftTaskCardView) with hardcoded props
 * to avoid the complexity of mocking LiveStore and other backend dependencies.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { For, Show } from 'solid-js';
import { Router } from '@solidjs/router';

import { Navbar } from '../components/layout/Navbar';
import { Footer } from '../components/layout/Footer';
import { SessionCardView } from '../components/task-feed/session/SessionCardView';
import { DraftTaskCardView } from '../components/task-feed/draft/DraftTaskCardView';
import { TaskFeedHeader } from '../components/task-feed/TaskFeedHeader';
import { BreadcrumbProvider } from '../contexts/BreadcrumbContext';
import type { SessionCardViewProps } from '../viewmodel/session-card-vm';
import type { DraftCardViewProps } from '../viewmodel/draft-card-vm';
import {
  formatSessionDate,
  getRepoName,
  getStatusDisplayInfo,
  shouldShowActivity,
  truncatePrompt,
} from '../viewmodel/session-card-vm';
import { getSaveStatusDisplayInfo, truncateDraftPrompt } from '../viewmodel/draft-card-vm';
import type { SaveStatusType } from '../components/task-feed/draft/SaveStatus';

// =============================================================================
// Mock data factories
// =============================================================================

/**
 * Creates mock session card view props for stories.
 */
const createSessionViewProps = (
  overrides?: Partial<SessionCardViewProps>,
): SessionCardViewProps => {
  const sessionId = overrides?.sessionId ?? 'session-1';
  const sessionStatus = overrides?.sessionStatus ?? 'running';
  const prompt =
    overrides?.prompt ?? 'Implement new authentication feature with OAuth2 support';
  const repoUrl = 'https://github.com/example/project.git';
  const createdAtIso = overrides?.createdAtIso ?? '2026-01-26T10:00:00Z';
  const statusInfo = getStatusDisplayInfo(sessionStatus);

  return {
    sessionId,
    prompt,
    truncatedPrompt: overrides?.truncatedPrompt ?? truncatePrompt(prompt),
    detailHref: `/tasks/${sessionId}`,
    sessionStatus,
    statusIcon: overrides?.statusIcon ?? statusInfo.icon,
    statusColor: overrides?.statusColor ?? statusInfo.color,
    repoName: overrides?.repoName ?? getRepoName(repoUrl),
    branch: overrides?.branch ?? 'main',
    agentType: overrides?.agentType ?? 'claude-code',
    agentVersion: overrides?.agentVersion ?? 'v1.0.0',
    createdAtIso,
    createdAtFormatted: overrides?.createdAtFormatted ?? formatSessionDate(createdAtIso),
    showActivity: overrides?.showActivity ?? shouldShowActivity(sessionStatus),
    activityLines: overrides?.activityLines ?? ['', '', ''],
    canStop: overrides?.canStop ?? false,
    canCancel: overrides?.canCancel ?? false,
    isSelected: overrides?.isSelected ?? false,
    onSelect: overrides?.onSelect ?? (() => {}),
    onStop: overrides?.onStop ?? (() => {}),
    onCancel: overrides?.onCancel ?? (() => {}),
  };
};

/**
 * Creates mock draft card view props for stories.
 */
const createDraftViewProps = (overrides?: Partial<DraftCardViewProps>): DraftCardViewProps => {
  const draftId = overrides?.draftId ?? 'draft-1';
  const prompt = overrides?.prompt ?? '';
  const saveStatus: SaveStatusType = overrides?.saveStatus ?? 'saved';
  const saveStatusInfo = getSaveStatusDisplayInfo(saveStatus);
  const agentSelections = overrides?.agentSelections ?? [];
  const totalInstances = agentSelections.reduce((sum, sel) => sum + sel.instances, 0);
  const canSubmit = overrides?.canSubmit ?? false;
  const isSubmitting = overrides?.isSubmitting ?? false;

  return {
    draftId,
    prompt,
    truncatedPrompt: overrides?.truncatedPrompt ?? truncateDraftPrompt(prompt),
    isPromptEmpty: overrides?.isPromptEmpty ?? prompt.trim().length === 0,
    promptPlaceholder:
      overrides?.promptPlaceholder ?? 'Describe what you want the agent to do...',
    saveStatus,
    saveStatusText: overrides?.saveStatusText ?? saveStatusInfo.text,
    saveStatusIcon: overrides?.saveStatusIcon ?? saveStatusInfo.icon,
    saveStatusColor: overrides?.saveStatusColor ?? saveStatusInfo.color,
    saveStatusBgColor: overrides?.saveStatusBgColor ?? saveStatusInfo.bgColor,
    agentSelections,
    hasAgentsSelected: overrides?.hasAgentsSelected ?? totalInstances > 0,
    totalAgentInstances: overrides?.totalAgentInstances ?? totalInstances,
    agentSummary:
      overrides?.agentSummary ?? (totalInstances > 0 ? `${totalInstances} instances` : 'No agents selected'),
    selectedRepository: overrides?.selectedRepository ?? null,
    selectedBranch: overrides?.selectedBranch ?? '',
    canSubmit,
    isSubmitting,
    submitButtonText: overrides?.submitButtonText ?? (isSubmitting ? '...' : 'Go'),
    isSelected: overrides?.isSelected ?? false,
    onPromptInput: overrides?.onPromptInput ?? (() => {}),
    onPromptKeyDown: overrides?.onPromptKeyDown ?? (() => {}),
    onPromptFocus: overrides?.onPromptFocus ?? (() => {}),
    registerPromptTextarea: overrides?.registerPromptTextarea ?? (() => {}),
    onRepositoryChange: overrides?.onRepositoryChange ?? (() => {}),
    onBranchChange: overrides?.onBranchChange ?? (() => {}),
    onAgentSelectionsChange: overrides?.onAgentSelectionsChange ?? (() => {}),
    onSubmit: overrides?.onSubmit ?? (() => {}),
    onRemove: overrides?.onRemove ?? (() => {}),
  };
};

// =============================================================================
// Mock Footer component (no context dependencies)
// =============================================================================

/**
 * Simplified footer for stories that doesn't require DraftContext or FocusContext.
 */
const MockFooter = () => {
  return (
    <footer
      class={`
        flex items-center justify-between border-t border-gray-200 bg-white px-4
        py-2 text-sm
      `}
      role="contentinfo"
      aria-label="Keyboard shortcuts"
    >
      <div class="flex items-center" role="toolbar" aria-label="Actions">
        <button
          class={`
            flex cursor-pointer items-center gap-1 rounded border
            border-blue-700 bg-blue-600 px-3 py-1 text-xs text-white
            transition-colors
            hover:bg-blue-700
          `}
          aria-label="New draft task (Ctrl+N)"
        >
          <kbd class="font-semibold">Ctrl+N</kbd>
          <span>New Draft Task</span>
        </button>
      </div>

      <div class="flex items-center gap-2" role="toolbar" aria-label="Keyboard shortcuts">
        <div
          class={`
            flex items-center gap-1 rounded border border-gray-200 bg-gray-100
            px-2 py-1 text-xs text-gray-700
          `}
          aria-label="Keyboard shortcut: Navigate between tasks"
        >
          <kbd class="font-semibold">Up/Down</kbd>
          <span>Navigate</span>
        </div>
        <div
          class={`
            flex items-center gap-1 rounded border border-gray-200 bg-gray-100
            px-2 py-1 text-xs text-gray-700
          `}
          aria-label="Keyboard shortcut: Enter to go"
        >
          <kbd class="font-semibold">Enter</kbd>
          <span>Go</span>
        </div>
      </div>
    </footer>
  );
};

// =============================================================================
// Page layout wrapper
// =============================================================================

/**
 * Wrapper component that provides the full page layout structure.
 */
const PageLayout = (props: { children: any }) => {
  return (
    <Router>
      <BreadcrumbProvider>
        <div class="flex h-screen flex-col bg-white">
          <Navbar />
          <main id="main" class="flex-1 overflow-hidden">
            {props.children}
          </main>
          <MockFooter />
        </div>
      </BreadcrumbProvider>
    </Router>
  );
};

// =============================================================================
// Task feed page content (mock implementation)
// =============================================================================

const MockTaskFeed = (props: {
  drafts: DraftCardViewProps[];
  sessions: SessionCardViewProps[];
}) => {
  return (
    <section
      data-testid="task-feed"
      class="flex h-full flex-col"
      role="region"
      aria-label="Task feed"
    >
      {/* ARIA live region for screen reader announcements */}
      <div
        role="status"
        aria-live="polite"
        aria-atomic="true"
        class="sr-only"
        data-testid="keyboard-navigation-announcement"
      />

      {/* Header with filter controls */}
      <div class="flex items-center justify-between border-b border-gray-200 bg-white px-4 py-3">
        <h2 class="text-lg font-semibold text-gray-900">Tasks</h2>
        <div class="flex items-center gap-2">
          <select
            class="rounded-md border border-gray-300 px-3 py-1.5 text-sm"
            aria-label="Filter by status"
          >
            <option value="">All Sessions</option>
            <option value="running">Running</option>
            <option value="completed">Completed</option>
            <option value="failed">Failed</option>
          </select>
        </div>
      </div>

      {/* Scrollable content area */}
      <section
        class="flex-1 overflow-y-auto"
        role="region"
        tabindex="0"
        aria-label="Task list navigation"
      >
        <div class="p-4">
          {/* Drafts section */}
          <Show when={props.drafts.length > 0}>
            <div class="mb-6">
              <h3 class="mb-3 text-sm font-medium text-gray-500 uppercase tracking-wide">
                Drafts
              </h3>
              <div class="space-y-3">
                <For each={props.drafts}>
                  {draft => <DraftTaskCardView {...draft} />}
                </For>
              </div>
            </div>
          </Show>

          {/* Sessions section */}
          <Show when={props.sessions.length > 0}>
            <div>
              <h3 class="mb-3 text-sm font-medium text-gray-500 uppercase tracking-wide">
                Sessions
              </h3>
              <div class="space-y-3">
                <For each={props.sessions}>
                  {session => <SessionCardView {...session} />}
                </For>
              </div>
            </div>
          </Show>

          {/* Empty state */}
          <Show when={props.drafts.length === 0 && props.sessions.length === 0}>
            <div class="flex flex-col items-center justify-center py-12 text-center">
              <div class="mb-4 text-4xl" aria-hidden="true">
                <span role="img" aria-label="Rocket">&#x1F680;</span>
              </div>
              <h3 class="mb-2 text-lg font-medium text-gray-900">
                No tasks yet
              </h3>
              <p class="text-sm text-gray-500">
                Create a new draft task to get started with your first agent session.
              </p>
            </div>
          </Show>
        </div>
      </section>
    </section>
  );
};

// =============================================================================
// Task details page content (mock implementation)
// =============================================================================

const MockTaskDetails = (props: { session: SessionCardViewProps }) => {
  const mockModifiedFiles = [
    { path: 'src/auth/oauth2.ts', status: 'modified' as const, additions: 25, deletions: 3 },
    { path: 'src/config.ts', status: 'modified' as const, additions: 5, deletions: 1 },
    { path: 'tests/auth.test.ts', status: 'added' as const, additions: 120, deletions: 0 },
  ];

  return (
    <div class="min-h-full bg-gray-50" data-testid="task-details">
      <div class="flex h-full">
        {/* Left sidebar */}
        <div class="flex w-80 flex-col border-r border-gray-200 bg-white">
          {/* Modified files panel */}
          <div class="border-b border-gray-200 p-4">
            <h3 class="mb-3 text-sm font-medium text-gray-900">Modified Files</h3>
            <div class="mb-3">
              <input
                type="text"
                placeholder="Search files..."
                class="w-full rounded-md border border-gray-300 px-3 py-1.5 text-sm"
              />
            </div>
            <div class="space-y-1">
              <For each={mockModifiedFiles}>
                {file => (
                  <div
                    class="flex items-center justify-between rounded px-2 py-1.5 text-sm hover:bg-gray-50 cursor-pointer"
                  >
                    <span class="truncate text-gray-700">{file.path}</span>
                    <span class="text-xs text-gray-500">
                      +{file.additions} -{file.deletions}
                    </span>
                  </div>
                )}
              </For>
            </div>
          </div>

          {/* Agent activity panel */}
          <div class="flex-1 overflow-y-auto p-4">
            <h3 class="mb-3 text-sm font-medium text-gray-900">Agent Activity</h3>
            <div class="space-y-2">
              <div class="rounded bg-gray-50 p-2 text-xs text-gray-600">
                <span class="text-gray-400">10:23:15</span> Analyzing codebase structure...
              </div>
              <div class="rounded bg-gray-50 p-2 text-xs text-gray-600">
                <span class="text-gray-400">10:23:45</span> Running cargo check
              </div>
              <div class="rounded bg-blue-50 p-2 text-xs text-blue-700">
                <span class="text-blue-400">10:24:12</span> Modified src/auth/oauth2.ts (+25 -3)
              </div>
            </div>
          </div>

          {/* Chat box */}
          <div class="border-t border-gray-200 p-4">
            <div class="flex gap-2">
              <input
                type="text"
                placeholder="Send a message..."
                class="flex-1 rounded-md border border-gray-300 px-3 py-1.5 text-sm"
              />
              <button class="rounded-md bg-blue-600 px-3 py-1.5 text-sm text-white hover:bg-blue-700">
                Send
              </button>
            </div>
          </div>
        </div>

        {/* Main diff viewer area */}
        <div class="flex-1 overflow-y-auto bg-white p-4">
          <div class="mb-4 flex items-center justify-between">
            <h2 class="text-lg font-medium text-gray-900">{props.session.prompt}</h2>
            <span class={`text-sm ${props.session.statusColor}`}>
              {props.session.statusIcon} {props.session.sessionStatus}
            </span>
          </div>

          {/* Mock diff viewer */}
          <div class="space-y-6">
            <For each={mockModifiedFiles}>
              {file => (
                <div class="rounded-lg border border-gray-200">
                  <div class="flex items-center justify-between border-b border-gray-200 bg-gray-50 px-4 py-2">
                    <span class="text-sm font-medium text-gray-700">{file.path}</span>
                    <span class="text-xs text-gray-500">
                      +{file.additions} -{file.deletions}
                    </span>
                  </div>
                  <div class="p-4 font-mono text-xs">
                    <div class="text-green-600">+ export const authenticate = async () =&gt; &#123;</div>
                    <div class="text-green-600">+   // OAuth2 implementation</div>
                    <div class="text-green-600">+   return token;</div>
                    <div class="text-green-600">+ &#125;</div>
                    <div class="text-red-600">- // Old auth code</div>
                  </div>
                </div>
              )}
            </For>
          </div>
        </div>
      </div>
    </div>
  );
};

// =============================================================================
// Storybook configuration
// =============================================================================

/**
 * Dummy component for Storybook to associate stories with.
 */
const PageStoryComponent = () => null;

export default {
  title: 'Pages',
  component: PageStoryComponent,
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof PageStoryComponent>;

type Story = StoryObj<typeof PageStoryComponent>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Main dashboard with task feed showing sessions and drafts.
 *
 * This is the primary view users see when opening the application.
 * It displays:
 * - Navigation bar with logo and settings
 * - Task feed with drafts and active sessions
 * - Footer with keyboard shortcuts
 */
export const TaskFeedPage: Story = {
  render: () => {
    const mockDrafts: DraftCardViewProps[] = [
      createDraftViewProps({
        draftId: 'draft-1',
        prompt: 'Implement OAuth2 authentication with refresh token rotation',
        agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
        selectedRepository: {
          id: '1',
          name: 'agent-harbor-webui',
          url: 'https://github.com/example/agent-harbor-webui.git',
        },
        selectedBranch: 'main',
        canSubmit: true,
        saveStatus: 'saved',
      }),
    ];

    const mockSessions: SessionCardViewProps[] = [
      createSessionViewProps({
        sessionId: 'session-1',
        prompt: 'Add unit tests for the authentication module',
        sessionStatus: 'running',
        repoName: 'agent-harbor-core',
        branch: 'feature/auth-tests',
        activityLines: [
          'Thoughts: Analyzing test coverage',
          'Tool usage: grep',
          'File edits: tests/auth.test.ts (+50 -0)',
        ],
        canStop: true,
        canCancel: true,
      }),
      createSessionViewProps({
        sessionId: 'session-2',
        prompt: 'Fix TypeScript compilation errors in dashboard component',
        sessionStatus: 'completed',
        repoName: 'agent-harbor-webui',
        branch: 'main',
        showActivity: false,
        createdAtIso: '2026-01-26T09:30:00Z',
      }),
      createSessionViewProps({
        sessionId: 'session-3',
        prompt: 'Refactor database queries for better performance',
        sessionStatus: 'running',
        repoName: 'agent-harbor-core',
        branch: 'develop',
        activityLines: [
          '',
          'Thoughts: Identifying slow queries',
          'Tool usage: explain analyze',
        ],
        canStop: true,
        canCancel: true,
      }),
      createSessionViewProps({
        sessionId: 'session-4',
        prompt: 'Deploy application to staging environment',
        sessionStatus: 'failed',
        repoName: 'agent-harbor-infra',
        branch: 'release/v2.0',
        showActivity: false,
        createdAtIso: '2026-01-26T08:00:00Z',
      }),
    ];

    return (
      <PageLayout>
        <MockTaskFeed drafts={mockDrafts} sessions={mockSessions} />
      </PageLayout>
    );
  },
};

/**
 * Individual task details view with agent activity.
 *
 * This view is shown when a user clicks on a session to see details.
 * It displays:
 * - Modified files panel (left sidebar)
 * - Agent activity log
 * - Chat interface for interacting with the agent
 * - Diff viewer showing code changes (main area)
 */
export const TaskDetailsPage: Story = {
  render: () => {
    const session = createSessionViewProps({
      sessionId: 'session-detail',
      prompt: 'Implement OAuth2 authentication with refresh token rotation',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2',
      activityLines: [
        'Thoughts: Planning OAuth2 implementation',
        'Tool usage: read src/auth/index.ts',
        'File edits: src/auth/oauth2.ts (+25 -3)',
      ],
      canStop: true,
      canCancel: true,
    });

    return (
      <PageLayout>
        <MockTaskDetails session={session} />
      </PageLayout>
    );
  },
};

/**
 * Empty state page with no tasks or drafts.
 *
 * This is what users see when they first open the application
 * or when all tasks have been cleared. It displays:
 * - Empty state message encouraging users to create a task
 * - The footer with keyboard shortcut to create a new draft (Ctrl+N)
 */
export const EmptyStatePage: Story = {
  render: () => {
    return (
      <PageLayout>
        <MockTaskFeed drafts={[]} sessions={[]} />
      </PageLayout>
    );
  },
};
