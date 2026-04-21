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
import { For, Show, createSignal } from 'solid-js';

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
import { truncateDraftPrompt } from '../viewmodel/draft-card-vm';
import { ModifiedFiles } from '../components/task-details/ModifiedFiles';
import { FileDiff } from '../components/task-details/FileDiff';
import type { ModifiedFile } from '../components/task-details/file-types';
import type { SaveStatusType } from '../components/task-feed/draft/SaveStatus';

// Admin/portal components
import { TenantList } from '../components/admin/TenantList';
import { AuditLogViewer } from '../components/admin/AuditLogViewer';
import { TeamManagementObservability } from '../components/admin/TeamManagementObservability';
import { ConversationRecordingsBrowser } from '../components/admin/ConversationRecordingsBrowser';
import { createTeamObservabilitySampleSnapshot } from '../components/admin/team-observability-sample-data';
import { PortalDashboard } from '../components/portal/PortalDashboard';
import { PortalDocs } from '../components/portal/PortalDocs';
import { SupportTicketForm } from '../components/portal/SupportTicketForm';
import { BranchInsertionPoint } from '../components/task-details/BranchInsertionPoint';
import { ThoughtCard } from '../components/task-details/cards/ThoughtCard';
import { EditedCard } from '../components/task-details/cards/EditedCard';
import { UserCard } from '../components/task-details/cards/UserCard';
import { HeroCard } from '../components/task-details/HeroCard';
import { RanCard } from '../components/task-details/cards/RanCard';
import { useHeroCardDocking } from '../hooks/useHeroCardDocking';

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
    specSuggestions: overrides?.specSuggestions ?? {
      items: [],
      status: 'idle' as const,
      error: '',
      hasManualOverrides: false,
      isPanelVisible: false,
      isCollapsed: true,
      selectedCount: 0,
      totalCount: 0,
      onToggleCollapse: () => {},
      onCycleFileState: () => {},
      onClearOverrides: () => {},
    },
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
    { name: 'Team Analytics', href: '/admin/team-analytics' },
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
              <div class="grid grid-cols-1 lg:grid-cols-2 gap-3">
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
 * Mock data for the task details story.
 */
const mockFiles: ModifiedFile[] = [
  { id: '1', path: 'src/auth/oauth2.ts', status: 'modified', linesAdded: 25, linesRemoved: 3 },
  { id: '2', path: 'src/config.ts', status: 'modified', linesAdded: 5, linesRemoved: 1 },
  { id: '3', path: 'tests/auth.test.ts', status: 'added', linesAdded: 120, linesRemoved: 0 },
];

// A realistic unified diff string with paired changes for intra-line highlighting
const mockDiffContent = `@@ -1,8 +1,12 @@
 use std::collections::HashMap;
 use serde::Deserialize;
-fn authenticate() {
+pub async fn authenticate(config: &AuthConfig) -> Result<Token, AuthError> {
+    let client = reqwest::Client::new();
+    let response = client.post(&config.token_url)
+        .json(&serde_json::json!({ "grant_type": "client_credentials" }))
+        .send().await?;
     Ok(token)
 }`;

/**
 * Task details content using real presentational components.
 *
 * Uses real ModifiedFiles and FileDiff components with mock data.
 * The AgentActivity section remains styled inline since the real
 * AgentActivity component requires SSE data.
 */
const TaskDetailsContent = (props: { session: SessionCardViewProps }) => {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');
  const [selectedFileIndex, setSelectedFileIndex] = createSignal(0);
  const { isDocked, registerHeroRef, undock } = useHeroCardDocking();

  const filteredFiles = () => {
    const filter = statusFilter();
    if (filter === 'all') return mockFiles;
    return mockFiles.filter(f => f.status === filter);
  };

  return (
    <div class="flex h-full bg-gray-950" data-testid="task-details">
      {/* Left sidebar with real ModifiedFiles */}
      <div class="flex w-80 flex-col border-r border-gray-800 bg-gray-900">
        <ModifiedFiles
          files={filteredFiles()}
          searchQuery={searchQuery()}
          onSearchChange={setSearchQuery}
          statusFilter={statusFilter()}
          onStatusFilterChange={setStatusFilter}
          onFileSelect={file => {
            const idx = mockFiles.findIndex(f => f.path === file.path);
            if (idx >= 0) setSelectedFileIndex(idx);
          }}
        />
        {/* Activity timeline with fork insertion points */}
        <div class="flex-1 overflow-y-auto p-4">
          <div class="flex items-center gap-2 mb-3">
            <div class="h-1.5 w-1.5 rounded-full bg-brand" />
            <h3 class="text-sm font-medium text-white">Agent Activity</h3>
          </div>
          <div class="space-y-0">
            <UserCard
              content="Implement OAuth2 authentication with refresh tokens"
              inputType="text"
              isConfirmed={true}
              timestamp="10:22:00"
            />
            <BranchInsertionPoint position={0} onBranch={pos => console.log('Branch at', pos)} />
            <ThoughtCard
              thought="I'll analyze the existing auth module and implement OAuth2 with PKCE flow and refresh token rotation..."
              timestamp="10:23:15"
            />
            <BranchInsertionPoint position={1} onBranch={pos => console.log('Branch at', pos)} />
            <EditedCard
              files={[{ path: 'src/auth/oauth2.ts', linesAdded: 25, linesRemoved: 3 }]}
              timestamp="10:24:00"
            />
            <BranchInsertionPoint position={2} onBranch={pos => console.log('Branch at', pos)} />
          </div>
        </div>
        {/* Hero card showing currently active action */}
        <div class="border-t border-gray-800 p-4" ref={registerHeroRef}>
          <HeroCard
            elapsedMs={45000}
            isRunning={true}
            onStop={() => {}}
            isDocked={isDocked()}
            onUndock={undock}
          >
            <RanCard command="cargo test --all-features" exitCode={-1} timestamp="10:24:30" />
          </HeroCard>
        </div>
      </div>

      {/* Main content with real FileDiff */}
      <div class="flex-1 overflow-y-auto">
        <div class="sticky top-0 z-20 border-b border-gray-800 bg-gray-950 px-4 py-3">
          <div class="flex items-center justify-between">
            <h2 class="text-lg font-medium text-white">{props.session.prompt}</h2>
            <span class="text-sm text-orange-400">● running</span>
          </div>
        </div>
        <FileDiff
          file={mockFiles[selectedFileIndex()]!}
          index={selectedFileIndex()}
          totalFiles={mockFiles.length}
          onNavigate={(direction, currentIndex) => {
            if (direction === 'next' && currentIndex < mockFiles.length - 1) {
              setSelectedFileIndex(currentIndex + 1);
            } else if (direction === 'prev' && currentIndex > 0) {
              setSelectedFileIndex(currentIndex - 1);
            }
          }}
          diffContent={mockDiffContent}
        />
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
        changeSummary: '3 files (+42 -18)',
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
        changeSummary: '1 file (+5 -2)',
      }),
      createSessionViewProps({
        sessionId: 'session-5',
        prompt: 'Migrate user table schema and update API endpoints',
        sessionStatus: 'paused',
        repoName: 'agent-harbor-core',
        branch: 'feature/db-migration',
        activityLines: [
          'Thoughts: Waiting for user confirmation on destructive migration',
          'Tool usage: read migrations/002_alter_users.sql',
          '',
        ],
        canStop: true,
        canCancel: true,
        createdAtIso: '2026-01-26T09:45:00Z',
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

/** Admin dashboard overview page. */
export const AdminDashboardPage: Story = {
  render: () => (
    <AdminPageLayout activeNav="Dashboard">
      <div class="space-y-6">
        <div>
          <h1 class="text-2xl font-mono font-bold text-white">Dashboard</h1>
          <p class="mt-1 text-sm text-gray-400">Overview of your Agent Harbor deployment.</p>
        </div>
        <div class="rounded-xl border border-gray-800/60 bg-gray-900 p-8 text-center">
          <p class="text-gray-400">Dashboard stats will load from the API.</p>
          <p class="text-xs text-gray-500 mt-2">
            In production, this shows tenant counts, session metrics, and quick actions.
          </p>
        </div>
      </div>
    </AdminPageLayout>
  ),
};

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

/** Admin team analytics page. */
export const AdminTeamAnalyticsPage: Story = {
  render: () => (
    <AdminPageLayout activeNav="Team Analytics">
      <TeamManagementObservability snapshot={createTeamObservabilitySampleSnapshot('7d')} />
    </AdminPageLayout>
  ),
};

/** Admin conversation recordings browser page. */
export const AdminConversationRecordingsPage: Story = {
  render: () => (
    <AdminPageLayout activeNav="Team Analytics">
      <ConversationRecordingsBrowser
        snapshot={createTeamObservabilitySampleSnapshot('7d')}
        initialMemberId="member-katherine"
        onOpenRecording={() => {}}
      />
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
