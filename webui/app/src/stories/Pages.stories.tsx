/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for full page layouts.
 *
 * These stories render real page components wrapped in StorybookProviders
 * (which supply the required context providers without a running backend).
 * This ensures stories always reflect the actual UI — theme changes, layout
 * updates, and component refactors automatically propagate here.
 *
 * For the main app pages (TaskFeed, TaskDetails), the view-layer components
 * (SessionCardView, DraftTaskCardView) are used directly with mock props,
 * since the full TaskFeed component requires live SSE connections.
 *
 * For admin/portal pages, the real route components are rendered directly
 * since they gracefully handle API errors by showing error/empty states.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { For, Show } from 'solid-js';

import { StorybookProviders } from './MockProviders';
import { TaskFeedHeader } from '../components/task-feed/TaskFeedHeader';
import { SessionCardView } from '../components/task-feed/session/SessionCardView';
import { DraftTaskCardView } from '../components/task-feed/draft/DraftTaskCardView';
import type { SessionCardViewProps } from '../viewmodel/session-card-vm';
import type { DraftCardViewProps } from '../viewmodel/draft-card-vm';
import {
  formatSessionDate,
  getRepoName,
  shouldShowActivity,
  truncatePrompt,
} from '../viewmodel/session-card-vm';
import { getStatusDisplay } from '../components/task-feed/session/SessionStatusDisplay';
import { truncateDraftPrompt } from '../viewmodel/draft-card-vm';
import type { SaveStatusType } from '../components/task-feed/draft/SaveStatus';

// Admin/portal components
import { TenantList } from '../components/admin/TenantList';
import { AuditLogViewer } from '../components/admin/AuditLogViewer';
import { PortalDashboard } from '../components/portal/PortalDashboard';
import { PortalDocs } from '../components/portal/PortalDocs';
import { SupportTicketForm } from '../components/portal/SupportTicketForm';

// =============================================================================
// Mock data factories
// =============================================================================

const createSessionViewProps = (
  overrides?: Partial<SessionCardViewProps>,
): SessionCardViewProps => {
  const sessionId = overrides?.sessionId ?? 'session-1';
  const sessionStatus = overrides?.sessionStatus ?? 'running';
  const prompt = overrides?.prompt ?? 'Implement new authentication feature with OAuth2 support';
  const repoUrl = 'https://github.com/example/project.git';
  const createdAtIso = overrides?.createdAtIso ?? '2026-01-26T10:00:00Z';

  return {
    sessionId,
    prompt,
    truncatedPrompt: overrides?.truncatedPrompt ?? truncatePrompt(prompt),
    detailHref: `/tasks/${sessionId}`,
    sessionStatus,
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

const createDraftViewProps = (overrides?: Partial<DraftCardViewProps>): DraftCardViewProps => {
  const draftId = overrides?.draftId ?? 'draft-1';
  const prompt = overrides?.prompt ?? '';
  const saveStatus: SaveStatusType = overrides?.saveStatus ?? 'saved';
  const agentSelections = overrides?.agentSelections ?? [];
  const totalInstances = agentSelections.reduce((sum, sel) => sum + sel.instances, 0);
  const canSubmit = overrides?.canSubmit ?? false;
  const isSubmitting = overrides?.isSubmitting ?? false;

  return {
    draftId,
    prompt,
    truncatedPrompt: overrides?.truncatedPrompt ?? truncateDraftPrompt(prompt),
    isPromptEmpty: overrides?.isPromptEmpty ?? prompt.trim().length === 0,
    promptPlaceholder: overrides?.promptPlaceholder ?? 'Describe what you want the agent to do...',
    saveStatus,
    agentSelections,
    hasAgentsSelected: overrides?.hasAgentsSelected ?? totalInstances > 0,
    totalAgentInstances: overrides?.totalAgentInstances ?? totalInstances,
    agentSummary:
      overrides?.agentSummary ??
      (totalInstances > 0 ? `${totalInstances} instances` : 'No agents selected'),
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
// Reusable layout wrappers using real components
// =============================================================================

/**
 * Main app layout mirroring routes/(app).tsx.
 *
 * Uses inline header/footer instead of the real Navbar/Footer components
 * because those use <A> links from @solidjs/router which conflict with
 * Storybook's Route-based rendering. The real Navbar and Footer have
 * their own dedicated stories (Layout/Navbar, Layout/Footer).
 */
const AppPageLayout = (props: { children: any }) => {
  return (
    <StorybookProviders>
      <div class="flex h-screen flex-col bg-gray-950">
        <header class="border-b border-white/10 bg-gray-950/80 px-6 py-3 backdrop-blur-md">
          <div class="flex items-center">
            <div class="flex items-center space-x-3">
              <div class="h-8 w-8 rounded-lg bg-brand/20 flex items-center justify-center text-brand font-bold text-sm">
                AH
              </div>
              <h1 class="text-xl font-bold text-white">Agent Harbor</h1>
            </div>
          </div>
        </header>
        <main id="main" class="flex-1 overflow-hidden">
          {props.children}
        </main>
        <footer class="flex items-center justify-between border-t border-gray-800 bg-[#0d1117] px-4 py-2 font-mono text-[9px] text-gray-600">
          <span>
            <span class="text-gray-400 font-bold">Ctrl+N</span> New task
          </span>
          <span>
            <span class="text-gray-400 font-bold">↑↓</span> Navigate
          </span>
        </footer>
      </div>
    </StorybookProviders>
  );
};

/**
 * Admin layout using real sidebar structure.
 * Mirrors the structure of routes/admin.tsx.
 */
const AdminPageLayout = (props: { children: any; activeNav?: string }) => {
  const navItems = [
    { name: 'Dashboard', href: '/admin' },
    { name: 'Tenants', href: '/admin/tenants' },
    { name: 'Audit Logs', href: '/admin/audit' },
    { name: 'Settings', href: '/admin/settings' },
  ];

  return (
    <StorybookProviders>
      <div class="flex h-screen bg-gray-950">
        <aside class="hidden w-64 flex-shrink-0 border-r border-gray-800 bg-gray-900 md:block">
          <div class="flex h-16 items-center border-b border-gray-800 px-6">
            <span class="text-lg font-semibold text-white">Admin</span>
          </div>
          <nav class="mt-6 px-3">
            <ul class="space-y-1">
              {navItems.map(item => (
                <li>
                  <a
                    href={item.href}
                    class={`group flex items-center rounded-lg px-3 py-2 text-sm font-medium ${
                      item.name === (props.activeNav ?? 'Dashboard')
                        ? 'bg-brand/10 text-brand'
                        : 'text-gray-400 hover:bg-gray-800 hover:text-white'
                    }`}
                  >
                    {item.name}
                  </a>
                </li>
              ))}
            </ul>
          </nav>
        </aside>
        <div class="flex flex-1 flex-col overflow-hidden">
          <main class="flex-1 overflow-y-auto p-6">{props.children}</main>
        </div>
      </div>
    </StorybookProviders>
  );
};

/**
 * Portal layout using real sidebar structure.
 * Mirrors the structure of routes/portal.tsx.
 */
const PortalPageLayout = (props: { children: any; activeNav?: string }) => {
  const navItems = [
    { name: 'Dashboard', href: '/portal' },
    { name: 'API Keys', href: '/portal/api-keys' },
    { name: 'Usage', href: '/portal/usage' },
    { name: 'Documentation', href: '/portal/docs' },
    { name: 'Support', href: '/portal/support' },
    { name: 'Billing', href: '/portal/billing' },
  ];

  return (
    <StorybookProviders>
      <div class="flex h-screen bg-gray-950">
        <aside class="hidden w-64 flex-shrink-0 border-r border-gray-800 bg-gray-900 md:block">
          <div class="flex h-16 items-center border-b border-gray-800 px-6">
            <span class="text-lg font-semibold text-white">Portal</span>
          </div>
          <nav class="mt-6 px-3">
            <ul class="space-y-1">
              {navItems.map(item => (
                <li>
                  <a
                    href={item.href}
                    class={`group flex items-center rounded-lg px-3 py-2 text-sm font-medium ${
                      item.name === (props.activeNav ?? 'Dashboard')
                        ? 'bg-brand/10 text-brand'
                        : 'text-gray-400 hover:bg-gray-800 hover:text-white'
                    }`}
                  >
                    {item.name}
                  </a>
                </li>
              ))}
            </ul>
          </nav>
        </aside>
        <div class="flex flex-1 flex-col overflow-hidden">
          <main class="flex-1 overflow-y-auto p-6">{props.children}</main>
        </div>
      </div>
    </StorybookProviders>
  );
};

/**
 * Task feed content using real presentational components.
 *
 * Note: We use SessionCardView/DraftTaskCardView directly rather than the full
 * TaskFeed component because TaskFeed requires live SSE connections and complex
 * context interactions (keyboard navigation, draft submission). The view
 * components render identically to what users see.
 */
const TaskFeedContent = (props: {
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
      <TaskFeedHeader />
      <section
        class="flex-1 overflow-y-auto"
        role="region"
        tabindex="0"
        aria-label="Task list navigation"
      >
        <div class="p-4">
          <Show when={props.drafts.length > 0}>
            <div class="mb-6">
              <h3 class="mb-3 text-sm font-medium text-gray-400 uppercase tracking-wide">Drafts</h3>
              <div class="space-y-3">
                <For each={props.drafts}>{draft => <DraftTaskCardView {...draft} />}</For>
              </div>
            </div>
          </Show>
          <Show when={props.sessions.length > 0}>
            <div>
              <h3 class="mb-3 text-sm font-medium text-gray-400 uppercase tracking-wide">
                Sessions
              </h3>
              <div class="space-y-3">
                <For each={props.sessions}>{session => <SessionCardView {...session} />}</For>
              </div>
            </div>
          </Show>
          <Show when={props.drafts.length === 0 && props.sessions.length === 0}>
            <div class="flex flex-col items-center justify-center py-24 text-center">
              <div class="mb-6 h-16 w-16 rounded-2xl bg-brand/10 border border-brand/20 flex items-center justify-center">
                <svg
                  class="h-8 w-8 text-brand"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="1.5"
                    d="M12 4v16m8-8H4"
                  />
                </svg>
              </div>
              <h3 class="mb-2 text-xl font-bold text-white">No tasks yet</h3>
              <p class="text-sm text-gray-400 max-w-md">
                Press{' '}
                <span class="font-mono text-gray-300 bg-gray-800 px-1.5 py-0.5 rounded text-xs">
                  Ctrl+N
                </span>{' '}
                to create your first draft task and start an agent session.
              </p>
            </div>
          </Show>
        </div>
      </section>
    </section>
  );
};

/**
 * Task details content using real presentational components.
 */
const TaskDetailsContent = (props: { session: SessionCardViewProps }) => {
  const mockModifiedFiles = [
    { path: 'src/auth/oauth2.ts', status: 'modified' as const, additions: 25, deletions: 3 },
    { path: 'src/config.ts', status: 'modified' as const, additions: 5, deletions: 1 },
    { path: 'tests/auth.test.ts', status: 'added' as const, additions: 120, deletions: 0 },
  ];

  const statusDisplay = () => getStatusDisplay(props.session.sessionStatus);

  return (
    <div class="min-h-full bg-gray-950" data-testid="task-details">
      <div class="flex h-full">
        <div class="flex w-80 flex-col border-r border-gray-800 bg-gray-900">
          <div class="border-b border-gray-800 p-4">
            <div class="flex items-center gap-2">
              <div class="h-1.5 w-1.5 rounded-full bg-brand"></div>
              <h3 class="mb-3 text-sm font-medium text-white">Modified Files</h3>
            </div>
            <div class="space-y-1">
              <For each={mockModifiedFiles}>
                {file => (
                  <div class="flex items-center justify-between rounded px-2 py-1.5 text-sm hover:bg-gray-800 cursor-pointer">
                    <span class="truncate text-gray-300">{file.path}</span>
                    <span class="text-xs text-gray-400">
                      +{file.additions} -{file.deletions}
                    </span>
                  </div>
                )}
              </For>
            </div>
          </div>
          <div class="flex-1 overflow-y-auto p-4">
            <div class="flex items-center gap-2">
              <div class="h-1.5 w-1.5 rounded-full bg-brand"></div>
              <h3 class="mb-3 text-sm font-medium text-white">Agent Activity</h3>
            </div>
            <div class="space-y-2">
              <div class="rounded bg-gray-800 p-2 text-xs text-gray-400">
                <span class="text-gray-500">10:23:15</span> Analyzing codebase structure...
              </div>
              <div class="rounded bg-gray-800 p-2 text-xs text-gray-400">
                <span class="text-gray-500">10:23:45</span> Running cargo check
              </div>
              <div class="rounded border-l-2 border-brand bg-brand/10 p-2 text-xs text-brand">
                <span>10:24:12</span> Modified src/auth/oauth2.ts (+25 -3)
              </div>
            </div>
          </div>
        </div>
        <div class="flex-1 overflow-y-auto bg-gray-900 p-4">
          <div class="mb-4 flex items-center justify-between">
            <h2 class="text-lg font-medium text-white">{props.session.prompt}</h2>
            <span class={`text-sm ${statusDisplay().color}`}>
              {statusDisplay().icon} {props.session.sessionStatus}
            </span>
          </div>
          {/* Mock diff viewer matching real DiffViewer visual output */}
          <div class="space-y-6">
            <For each={mockModifiedFiles}>
              {file => (
                <div class="rounded-xl border border-gray-800 overflow-hidden">
                  <div class="flex items-center justify-between border-b border-gray-800 bg-gray-800/80 px-4 py-2.5">
                    <span class="text-sm font-mono font-medium text-gray-300">{file.path}</span>
                    <span class="text-xs font-mono text-gray-500">
                      <span class="text-green-400">+{file.additions}</span>{' '}
                      <span class="text-red-400">-{file.deletions}</span>
                    </span>
                  </div>
                  <div class="font-mono text-xs leading-relaxed">
                    {/* Hunk header */}
                    <div class="flex" style={{ 'background-color': '#1a1f35' }}>
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-gray-600 select-none border-r border-gray-800/50">
                        ...
                      </div>
                      <div class="px-3 py-0.5 text-purple-400">@@ -1,8 +1,12 @@</div>
                    </div>
                    {/* Context line */}
                    <div class="flex hover:bg-gray-800/30">
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-gray-600 select-none border-r border-gray-800/50">
                        1
                      </div>
                      <div class="px-3 py-0.5 text-gray-400">
                        <span class="text-purple-400">use</span> std::collections::HashMap;
                      </div>
                    </div>
                    {/* Context line */}
                    <div class="flex hover:bg-gray-800/30">
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-gray-600 select-none border-r border-gray-800/50">
                        2
                      </div>
                      <div class="px-3 py-0.5 text-gray-400">
                        <span class="text-purple-400">use</span> serde::Deserialize;
                      </div>
                    </div>
                    {/* Removed line */}
                    <div class="flex" style={{ 'background-color': '#3c1923' }}>
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-red-400/60 select-none border-r border-gray-800/50">
                        3
                      </div>
                      <div class="px-3 py-0.5">
                        <span class="text-red-400">-</span>
                        <span class="text-red-300">
                          {' '}
                          <span class="text-purple-400">fn</span>{' '}
                          <span class="text-cyan-300">authenticate</span>() {'{'}
                        </span>
                      </div>
                    </div>
                    {/* Added lines */}
                    <div class="flex" style={{ 'background-color': '#193223' }}>
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-green-400/60 select-none border-r border-gray-800/50">
                        3
                      </div>
                      <div class="px-3 py-0.5">
                        <span class="text-green-400">+</span>
                        <span class="text-green-300">
                          {' '}
                          <span class="text-purple-400">pub</span>{' '}
                          <span class="text-purple-400">async</span>{' '}
                          <span class="text-purple-400">fn</span>{' '}
                          <span class="text-cyan-300">authenticate</span>(config: &AuthConfig) -
                          {'>'} Result{'<'}Token, AuthError{'>'} {'{'}
                        </span>
                      </div>
                    </div>
                    <div class="flex" style={{ 'background-color': '#193223' }}>
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-green-400/60 select-none border-r border-gray-800/50">
                        4
                      </div>
                      <div class="px-3 py-0.5">
                        <span class="text-green-400">+</span>
                        <span class="text-green-300">
                          {' '}
                          <span class="text-purple-400">let</span> client = reqwest::Client::new();
                        </span>
                      </div>
                    </div>
                    <div class="flex" style={{ 'background-color': '#193223' }}>
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-green-400/60 select-none border-r border-gray-800/50">
                        5
                      </div>
                      <div class="px-3 py-0.5">
                        <span class="text-green-400">+</span>
                        <span class="text-green-300">
                          {' '}
                          <span class="text-purple-400">let</span> response =
                          client.post(&config.token_url)
                        </span>
                      </div>
                    </div>
                    <div class="flex" style={{ 'background-color': '#193223' }}>
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-green-400/60 select-none border-r border-gray-800/50">
                        6
                      </div>
                      <div class="px-3 py-0.5">
                        <span class="text-green-400">+</span>
                        <span class="text-green-300">
                          {' '}
                          .json(&serde_json::json!({'{'}{' '}
                          <span class="text-yellow-300">"grant_type"</span>:{' '}
                          <span class="text-yellow-300">"client_credentials"</span> {'}'}))
                        </span>
                      </div>
                    </div>
                    <div class="flex" style={{ 'background-color': '#193223' }}>
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-green-400/60 select-none border-r border-gray-800/50">
                        7
                      </div>
                      <div class="px-3 py-0.5">
                        <span class="text-green-400">+</span>
                        <span class="text-green-300">
                          {' '}
                          .send().<span class="text-purple-400">await</span>?;
                        </span>
                      </div>
                    </div>
                    {/* Context line */}
                    <div class="flex hover:bg-gray-800/30">
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-gray-600 select-none border-r border-gray-800/50">
                        8
                      </div>
                      <div class="px-3 py-0.5 text-gray-400">
                        {'    '}
                        <span class="text-purple-400">Ok</span>(token)
                      </div>
                    </div>
                    <div class="flex hover:bg-gray-800/30">
                      <div class="w-16 shrink-0 text-right pr-2 py-0.5 text-gray-600 select-none border-r border-gray-800/50">
                        9
                      </div>
                      <div class="px-3 py-0.5 text-gray-400">{'}'}</div>
                    </div>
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
// Main App Stories
// =============================================================================

/** Main dashboard with task feed showing sessions and drafts. */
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
        activityLines: ['', 'Thoughts: Identifying slow queries', 'Tool usage: explain analyze'],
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
      <AppPageLayout>
        <TaskFeedContent drafts={mockDrafts} sessions={mockSessions} />
      </AppPageLayout>
    );
  },
};

/** Task details view with agent activity and diff viewer. */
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
      <AppPageLayout>
        <TaskDetailsContent session={session} />
      </AppPageLayout>
    );
  },
};

/** Empty state with no tasks or drafts. */
export const EmptyStatePage: Story = {
  render: () => {
    return (
      <AppPageLayout>
        <TaskFeedContent drafts={[]} sessions={[]} />
      </AppPageLayout>
    );
  },
};

// =============================================================================
// Admin Stories
// =============================================================================

/** Admin tenant list page. */
export const AdminTenantsPage: Story = {
  render: () => (
    <AdminPageLayout activeNav="Tenants">
      <div class="space-y-6">
        <div>
          <h1 class="text-2xl font-mono font-bold text-white">Tenants</h1>
          <p class="mt-1 text-sm text-gray-400">
            Manage tenant organizations and their configurations.
          </p>
        </div>
        <TenantList />
      </div>
    </AdminPageLayout>
  ),
};

/** Admin audit logs page. */
export const AdminAuditLogsPage: Story = {
  render: () => (
    <AdminPageLayout activeNav="Audit Logs">
      <div class="space-y-6">
        <div>
          <h1 class="text-2xl font-mono font-bold text-white">Audit Logs</h1>
          <p class="mt-1 text-sm text-gray-400">
            Review security events, access decisions, and administrative actions.
          </p>
        </div>
        <AuditLogViewer />
      </div>
    </AdminPageLayout>
  ),
};

// =============================================================================
// Portal Stories
// =============================================================================

/** Portal dashboard page. */
export const PortalDashboardPage: Story = {
  render: () => (
    <PortalPageLayout activeNav="Dashboard">
      <PortalDashboard />
    </PortalPageLayout>
  ),
};

/** Portal API documentation page. */
export const PortalDocsPage: Story = {
  render: () => (
    <PortalPageLayout activeNav="Documentation">
      <PortalDocs />
    </PortalPageLayout>
  ),
};

/** Portal support ticket form page. */
export const PortalSupportPage: Story = {
  render: () => (
    <PortalPageLayout activeNav="Support">
      <SupportTicketForm />
    </PortalPageLayout>
  ),
};
