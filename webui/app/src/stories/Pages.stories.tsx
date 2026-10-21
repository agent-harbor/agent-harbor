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
 * (SessionCardView, InstructionsCard) are used directly with mock props,
 * since the full TaskFeed component requires live SSE connections.
 *
 * For admin/portal pages, the real route components are rendered directly
 * since they gracefully handle API errors by showing error/empty states.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { For, Show, createSignal, type JSX } from 'solid-js';

import { StorybookProviders } from './MockProviders';
import type { SessionCardViewProps } from '../viewmodel/session-card-vm';
import type { DraftCardViewProps } from '../viewmodel/draft-card-vm';
import { truncateDraftPrompt } from '../viewmodel/draft-card-vm';
import type { SaveStatusType } from '../components/task-feed/draft/SaveStatus';
import {
  formatSessionDate,
  getRepoName,
  shouldShowActivity,
  truncatePrompt,
} from '../viewmodel/session-card-vm';
import { FileDiff } from '../components/task-details/FileDiff';
import { ModifiedFiles } from '../components/task-details/ModifiedFiles';
import { InstructionsCard } from '../components/task-details/InstructionsCard';
import { SessionBreadcrumbs } from '../components/task-details/SessionBreadcrumbs';
import { ManagerPopupHeader } from '../components/task-details/ManagerPopupHeader';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '../components/task-details/TaskDetailsShell';
import { StartingPointSummary } from '../components/task-details/StartingPointSummary';
import { StartingPointMaintenanceStatus } from '../components/task-details/StartingPointMaintenanceStatus';
import { StartingPointImageGcStatus } from '../components/task-details/StartingPointImageGcStatus';
import type { ActiveAgent } from '../components/task-details/agent-roles';
import { TaskListItem } from '../components/task-details/TaskListItem';
import { TaskDetailsLayoutVM } from '../viewmodel/task-details-layout-vm';
import { buildTaskDetailsStartingPointSummary } from '../viewmodel/task-details-starting-point-summary-vm';
import { buildTaskDetailsStartingPointMaintenanceStatus } from '../viewmodel/task-details-starting-point-maintenance-vm';
import { buildTaskDetailsStartingPointImageGcStatus } from '../viewmodel/task-details-starting-point-image-gc-vm';

// Admin/portal components
import { TenantList } from '../components/admin/TenantList';
import { AuditLogViewer } from '../components/admin/AuditLogViewer';
import { PortalDashboard } from '../components/portal/PortalDashboard';
import { PortalDocs } from '../components/portal/PortalDocs';
import type { TenantListResponse, AuditLogResponse } from '../services/admin/types';
import type { PortalDashboardSummary } from '../services/portal/types';
import { SupportTicketForm } from '../components/portal/SupportTicketForm';
import { BranchInsertionPoint } from '../components/task-details/BranchInsertionPoint';
import { AccountMenu } from '../components/layout/AccountMenu';
import { DashboardContent } from '../components/layout/DashboardContent';
import type { FilterOption } from '../components/layout/FilterBar';
import type { AccountMenuData } from '../viewmodel/account-menu-vm';
import { InputRequiredIndicator } from '../components/common/InputRequiredIndicator';
import { TaskCard } from '../components/task-feed/session/TaskCard';
import { TaskProgressViewer } from '../components/task-details/TaskProgressViewer';
import type { FeedbackRequest } from '../components/common/FeedbackInbox';
import type { Milestone } from '../viewmodel/milestone-vm';
import type { SessionInfo } from '../viewmodel/session-breadcrumbs-vm';
import { ThoughtCard } from '../components/task-details/cards/ThoughtCard';
import { EditedCard } from '../components/task-details/cards/EditedCard';
import { UserCard } from '../components/task-details/cards/UserCard';
import { HeroCard } from '../components/task-details/HeroCard';
import { RanCard } from '../components/task-details/cards/RanCard';
import { ReadCard } from '../components/task-details/cards/ReadCard';
import {
  OutputInspectionModal,
  type OutputLine,
} from '../components/task-details/OutputInspectionModal';
import { useHeroCardDocking } from '../hooks/useHeroCardDocking';
import { ContextFilesPanel } from '../components/task-details/ContextFilesPanel';
import type { ContextFilesGrouped } from '../viewmodel/context-files-vm';
import {
  SubAgentActivityCard,
  DelegationActivityCard,
  OrchestrationActivityCard,
} from '../components/task-details/HarnessActivityCards';
import { SubSessionMenu } from '../components/task-details/SubSessionMenu';
import type { SubSessionInfo } from '../components/task-details/SubSessionMenu';
import { MilestoneProgressBar } from '../components/task-details/MilestoneProgress';
import type { MilestoneProgressResponse } from '../lib/api';

// Fixture data — mock API responses using REST client types
import {
  mockSession,
  mockBranchMaintenanceStatus,
  mockStartingPointImageGcStatus,
  mockEvents,
  mockActiveEvent,
  mockModifiedFiles,
  mockFileDiffs,
  mockTaskList,
  mockAvailableModels,
  groupEventsForTimeline,
  formatEventTimestamp,
  type TimelineEntry,
} from './fixtures/task-details';
import type {
  ThinkingEvent,
  ToolExecutionEvent,
  FileEditEvent,
  SessionFileReadEvent,
  SessionUserInputEvent,
} from '@agent-harbor/rest-client';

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
    availableRepositories: overrides?.availableRepositories ?? [],
    availableBranches: overrides?.availableBranches ?? [],
    availableModels: overrides?.availableModels ?? [],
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
    validationErrors: overrides?.validationErrors ?? [],
    launchExtras: overrides?.launchExtras ?? [],
    onApplyLaunchOptions: overrides?.onApplyLaunchOptions ?? (() => {}),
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
// Mock data for admin/portal pages (prevents real API calls in Storybook)
// =============================================================================

const mockTenantListData: TenantListResponse = {
  tenants: [
    {
      id: 'a1b2c3d4-0000-0000-0000-000000000001',
      name: 'Acme Corporation',
      slug: 'acme-corp',
      status: 'active',
      created_at: '2025-11-01T10:00:00Z',
      updated_at: '2026-01-20T15:30:00Z',
    },
    {
      id: 'a1b2c3d4-0000-0000-0000-000000000002',
      name: 'Globex Industries',
      slug: 'globex',
      status: 'active',
      created_at: '2025-12-15T08:00:00Z',
      updated_at: '2026-01-18T12:00:00Z',
    },
    {
      id: 'a1b2c3d4-0000-0000-0000-000000000003',
      name: 'Initech',
      slug: 'initech',
      status: 'suspended',
      created_at: '2025-10-01T09:00:00Z',
      updated_at: '2026-01-10T11:00:00Z',
    },
  ],
  total: 3,
};

const mockAuditLogData: AuditLogResponse = {
  entries: [
    {
      id: 1,
      tenant_id: 'a1b2c3d4-0000-0000-0000-000000000001',
      session_id: 'sess-001',
      timestamp: 1706270400,
      event_type: 'fs_access_decision',
      path: '/workspace/src/auth/oauth2.ts',
      operation: 'read',
      pid: 12345,
      allowed: true,
      created_at: '2026-01-26T10:00:00Z',
    },
    {
      id: 2,
      tenant_id: 'a1b2c3d4-0000-0000-0000-000000000001',
      timestamp: 1706270460,
      event_type: 'api_call',
      path: '/api/v1/sessions',
      operation: 'POST',
      pid: 12346,
      allowed: true,
      created_at: '2026-01-26T10:01:00Z',
    },
    {
      id: 3,
      tenant_id: 'a1b2c3d4-0000-0000-0000-000000000002',
      session_id: 'sess-002',
      timestamp: 1706270520,
      event_type: 'fs_access_decision',
      path: '/etc/passwd',
      operation: 'read',
      pid: 12347,
      allowed: false,
      reason: 'Path outside allowed workspace',
      created_at: '2026-01-26T10:02:00Z',
    },
  ],
  total: 3,
};

const mockPortalDashboardData: PortalDashboardSummary = {
  tenant: {
    id: 'a1b2c3d4-0000-0000-0000-000000000001',
    name: 'Acme Corporation',
    slug: 'acme-corp',
    created_at: '2025-11-01T10:00:00Z',
  },
  usage: {
    requests_today: 1247,
    storage_bytes_used: 536870912,
    active_sessions: 3,
    executor_count: 5,
    computed_at: '2026-01-26T10:00:00Z',
  },
  quotas: {
    max_requests_per_day: 10000,
    max_storage_bytes: 5368709120,
    max_concurrent_sessions: 10,
    max_executors: 20,
  },
  active_api_keys: 4,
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
/** Mock account data for local mode. */
const mockAccountData: AccountMenuData = {
  mode: 'local',
  teams: [
    {
      id: 'local',
      name: 'Local',
      role: 'admin',
      executors: [
        { id: 'mac-build-01', name: 'mac-build-01', os: 'macos', status: 'available' },
        { id: 'mac-dev-02', name: 'mac-dev-02', os: 'macos', status: 'available' },
        { id: 'linux-runner-1', name: 'linux-runner-1', os: 'linux', status: 'available' },
        { id: 'linux-runner-2', name: 'linux-runner-2', os: 'linux', status: 'busy' },
        { id: 'linux-gpu-01', name: 'linux-gpu-01', os: 'linux', status: 'available' },
      ],
      manager: {
        isOnline: true,
        channels: [
          {
            network: 'Slack',
            handle: '@agent-harbor-bot',
            status: 'online',
            url: 'https://slack.com/app',
          },
          { network: 'Discord', handle: 'AgentHarbor#1234', status: 'online' },
        ],
      },
    },
  ],
};

// Mock sessions for the SessionGraph in breadcrumbs
// Sessions data used by TaskProgressViewer (opened from progress bar click)
const _mockTaskSessions: SessionInfo[] = [
  {
    id: 'mgr',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T09:00:00Z',
  },
  {
    id: 'impl',
    name: 'Implement OAuth2 authentication',
    parentIds: ['mgr'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T09:05:00Z',
  },
  {
    id: 'coord',
    name: 'Coordinator',
    parentIds: ['impl'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T10:30:00Z',
  },
  {
    id: 'rev-sec',
    name: 'Security Review',
    parentIds: ['impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T10:32:00Z',
  },
  {
    id: 'rev-test',
    name: 'Test Integrity',
    parentIds: ['impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T10:33:00Z',
  },
  {
    id: 'sup',
    name: 'Supervisor',
    parentIds: ['impl', 'rev-sec', 'rev-test'],
    depth: 3,
    role: 'supervisor',
    status: 'running',
    createdAt: '2026-04-24T11:00:00Z',
  },
];

// Mock feedback requests
// Used by InputRequiredModal stories (not directly in page layout)
const _mockFeedbackRequests: FeedbackRequest[] = [
  {
    id: 'fb-1',
    taskId: 'task-1',
    taskName: 'OAuth2 Authentication',
    sessionName: 'Implementation',
    type: 'options',
    question: 'Which token storage strategy should we use?',
    options: [
      { id: 'httponly', label: 'HttpOnly cookies (recommended)' },
      { id: 'localstorage', label: 'LocalStorage with encryption' },
    ],
    createdAt: '2026-04-24T10:30:00Z',
  },
  {
    id: 'fb-2',
    taskId: 'task-1',
    taskName: 'OAuth2 Authentication',
    sessionName: 'Supervisor',
    type: 'confirmation',
    question: 'Security review passed. Deploy to staging?',
    createdAt: '2026-04-24T11:15:00Z',
  },
];

const AppPageLayout = (props: {
  children: any;
  headerLeft?: any;
  headerCenter?: any;
  headerRight?: any;
}) => {
  const [searchQuery, setSearchQuery] = createSignal('');

  return (
    <StorybookProviders>
      <div class="flex h-screen flex-col bg-surface-page">
        <header class="relative border-b border-white/[0.04] bg-surface-page px-4 py-2 z-30">
          <div class="flex items-center gap-3">
            {/* Leftmost: sidebar toggle */}
            {props.headerLeft}
            {/* Left: account menu (fixed) + elastic breadcrumb slot */}
            <div class="flex-shrink-0">
              <AccountMenu data={mockAccountData} />
            </div>
            <div class="flex min-w-0 flex-1 items-center gap-2">{props.headerCenter}</div>
            {/* Right: inbox + search */}
            <div class="flex items-center gap-2 flex-shrink-0">
              {/* Inbox indicator */}
              <InputRequiredIndicator
                blockedCount={1}
                feedbackCount={1}
                isWatching={false}
                onToggleWatching={() => {}}
                onOpenModal={() => console.log('Open inbox')}
              />
              {/* Search box (right-aligned) */}
              <div class="relative">
                <div class="flex items-center gap-1.5 rounded-lg border border-white/[0.06] bg-transparent hover:bg-surface-hover/20 px-2 py-1 focus-within:bg-surface-hover/30 focus-within:border-brand/50 focus-within:ring-1 focus-within:ring-brand/20 transition-all">
                  <svg
                    class="w-3.5 h-3.5 text-muted flex-shrink-0"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
                    />
                  </svg>
                  <input
                    type="text"
                    placeholder="Search specs, tasks, sessions..."
                    class="w-56 bg-transparent text-xs text-primary placeholder-muted outline-none font-mono"
                    value={searchQuery()}
                    onInput={e => setSearchQuery(e.currentTarget.value)}
                  />
                  <kbd class="hidden sm:inline rounded border border-white/[0.08] bg-surface-hover px-1 py-0.5 text-[8px] text-muted font-mono flex-shrink-0">
                    ⌘K
                  </kbd>
                </div>
                <Show when={searchQuery().length > 0}>
                  <div class="absolute top-full right-0 mt-1 w-80 rounded-lg border border-bdr bg-surface-page shadow-lg shadow-black/30 z-50 max-h-64 overflow-y-auto">
                    <div class="p-3 text-xs text-muted text-center">
                      Type to search across specs, tasks, and sessions...
                    </div>
                  </div>
                </Show>
              </div>
            </div>
            {/* Rightmost: sidebar toggle */}
            {props.headerRight}
          </div>
        </header>
        <main id="main" class="flex-1 overflow-hidden">
          {props.children}
        </main>
        <footer class="flex items-center justify-between border-t border-white/[0.04] bg-surface-page px-4 py-2 font-mono text-[9px] text-muted/50">
          <span class="flex items-center gap-1">
            <button
              class="hover:text-brand transition-colors cursor-pointer"
              onClick={() => console.log('New task')}
              title="Create new draft task"
            >
              <span class="text-secondary font-bold">Ctrl+N</span> New task
            </button>
            <span class="mx-1">·</span>
            <span>
              <span class="text-secondary font-bold">↑↓</span> Navigate
            </span>
            <span class="mx-1">·</span>
            <button
              class="hover:text-brand transition-colors cursor-pointer"
              onClick={() => console.log('Open inbox')}
              title="Open inbox (tasks requiring input)"
            >
              <span class="text-secondary font-bold">Ctrl+I</span> Open Inbox
            </button>
          </span>
          <span class="text-muted">Agent Harbor v0.7.0</span>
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
      <div class="flex h-screen bg-surface-page">
        <aside class="hidden w-64 flex-shrink-0 border-r border-bdr-subtle bg-surface-overlay md:block">
          <div class="flex h-16 items-center border-b border-bdr-subtle px-6">
            <span class="text-lg font-semibold text-heading">Admin</span>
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
                        : 'text-secondary hover:bg-surface-hover hover:text-heading'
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
      <div class="flex h-screen bg-surface-page">
        <aside class="hidden w-64 flex-shrink-0 border-r border-bdr-subtle bg-surface-overlay md:block">
          <div class="flex h-16 items-center border-b border-bdr-subtle px-6">
            <span class="text-lg font-semibold text-heading">Portal</span>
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
                        : 'text-secondary hover:bg-surface-hover hover:text-heading'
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
 * Note: We use SessionCardView/InstructionsCard directly rather than the full
 * TaskFeed component because TaskFeed requires live SSE connections and complex
 * context interactions (keyboard navigation, draft submission). The view
 * components render identically to what users see.
 */
/** Mock filter options for the dashboard. */
const mockRepoFilters: FilterOption[] = [
  { value: 'all', label: 'All repos', icon: '✱' },
  { value: 'agent-harbor', label: 'agent-harbor', icon: 'A' },
  { value: 'platform', label: 'platform', icon: 'P' },
  { value: 'agent-harbor.com', label: 'agent-harbor.com', icon: 'A' },
];

const mockStatusFilters: FilterOption[] = [
  { value: 'all', label: 'All status', color: 'bg-gray-400' },
  { value: 'running', label: 'running', color: 'bg-orange-400' },
  { value: 'completed', label: 'completed', color: 'bg-green-400' },
  { value: 'failed', label: 'failed', color: 'bg-red-400' },
  { value: 'paused', label: 'paused', color: 'bg-yellow-400' },
];

/**
 * Story wrapper for DashboardContent.
 * Maps DraftCardViewProps to InstructionsCardProps and provides mock filters.
 */
const TaskFeedContent = (props: {
  drafts: DraftCardViewProps[];
  sessions: SessionCardViewProps[];
}) => {
  const [repoFilter, setRepoFilter] = createSignal('all');
  const [statusFilter, setStatusFilter] = createSignal('all');
  // Map draft VM props to InstructionsCard props
  const draftCards = () =>
    props.drafts.map(draft => ({
      onSubmit: (text: string) => {
        draft.onSubmit();
        console.log('Submit:', text);
      },
      onRemove: draft.onRemove,
      showModelSelector: true as const,
      availableModels: mockAvailableModels,
      selectedModels: draft.agentSelections.map(a => ({
        model: a.model,
        count: a.instances,
      })),
      onModelsChange: (m: Array<{ model: string; count: number }>) => console.log('Models:', m),
      initialText: draft.prompt,
      saveStatus: draft.saveStatus,
      placeholder: draft.promptPlaceholder,
      ...(draft.validationErrors.length > 0 ? { validationErrors: draft.validationErrors } : {}),
    }));

  return (
    <DashboardContent
      drafts={draftCards()}
      hasSession={props.sessions.length > 0}
      renderSessions={() => (
        <div
          class="grid gap-3 items-start"
          style={{ 'grid-template-columns': 'repeat(auto-fill, minmax(320px, 1fr))' }}
        >
          <TaskCard
            taskId="t1"
            title="[Engineering] Implement OAuth2 PKCE & Outbound Secret Shielding"
            agentName="Claude Opus 4.6"
            currentMilestone="MITM Token Substitution"
            progress={{ completed: 2, total: 3 }}
            executiveSummary="M2/3 — wire-level secret shielding verified across 42 tests"
            inputState="normal"
            status="running"
            activity={[
              {
                text: 'Verifying synthetic token substitution in TLS proxy',
                type: 'thinking',
                elapsed: '18s',
              },
              {
                text: 'cargo nextest run -p ah-sandbox secret_shielding',
                type: 'tool',
                elapsed: '1m',
              },
              { text: 'crates/ah-sandbox/src/mitm.rs (+84 -12)', type: 'file_edit', elapsed: '3m' },
            ]}
            onStop={() => console.log('Stop')}
          />
          <TaskCard
            taskId="t2"
            title="[Marketing] Q4 Competitive Battlecards & Docs Site Launch"
            agentName="Gemini 2.5 Pro"
            currentMilestone="Positioning & /llms.txt"
            progress={{ completed: 3, total: 4 }}
            executiveSummary="M3/4 — 10-layer competitor matrix & /llms-full.txt ready"
            inputState="feedback"
            status="running"
            feedbackPreview="Promote live-marketing-website to production domain?"
            activity={[
              {
                text: 'apps/docs.agent-harbor.com/public/llms-full.txt (+316)',
                type: 'file_edit',
                elapsed: '35s',
              },
              {
                text: 'specs/Marketing/Competitors.md (+412 -28)',
                type: 'file_edit',
                elapsed: '2m',
              },
              { text: 'Running blind agent discoverability evals', type: 'tool', elapsed: '4m' },
            ]}
            onStop={() => console.log('Stop')}
          />
          <TaskCard
            taskId="t3"
            title="[Finance] Q3 Cloud Compute Ledger & Department Spend Audit"
            agentName="Codex"
            currentMilestone="Unit Economics"
            progress={{ completed: 2, total: 3 }}
            executiveSummary="M2/3 — reconciling per-second Hetzner/AWS executor burn vs quotas"
            inputState="normal"
            status="running"
            activity={[
              {
                text: 'Aggregating token & compute burn across 4 departments',
                type: 'thinking',
                elapsed: '40s',
              },
              { text: 'ah quota report --by-department --window 30d', type: 'tool', elapsed: '2m' },
              {
                text: 'reports/q3-unit-economics-ledger.csv (+140 -0)',
                type: 'file_edit',
                elapsed: '5m',
              },
            ]}
            onStop={() => console.log('Stop')}
          />
          <TaskCard
            taskId="t4"
            title="[Legal] Enterprise MSA Redlines & SOC 2 Type II Evidence Pack"
            agentName="Claude Sonnet 4.6"
            progress={{ completed: 3, total: 3 }}
            executiveSummary="Completed — 4 MSA indemnity clauses redlined, HIPAA BAA verified"
            inputState="normal"
            status="completed"
            activity={[]}
          />
          <TaskCard
            taskId="t5"
            title="[Finance] Enforce Hard Monthly Department Circuit-Breakers"
            agentName="Claude Opus 4.6"
            currentMilestone="Budget Governance"
            progress={{ completed: 1, total: 3 }}
            executiveSummary="M1/3 — pausing non-critical campaigns at $2,500/mo department cap"
            inputState="blocked"
            status="paused"
            feedbackPreview="Approve $2,500/mo hard cap for Marketing & Legal pools?"
            activity={[
              {
                text: 'Waiting for CFO / Manager approval on spend ceiling',
                type: 'thinking',
                elapsed: '6m',
              },
              { text: '.agents/config.toml (+22 -4)', type: 'file_edit', elapsed: '9m' },
              {
                text: 'crates/ah-quota/src/enforcer.rs (+64 -8)',
                type: 'file_edit',
                elapsed: '11m',
              },
            ]}
          />
          <TaskCard
            taskId="t6"
            title="[Engineering] Multi-OS Follower Verification (Linux, macOS, Windows)"
            agentName="Codex"
            currentMilestone="Cross-Platform CI"
            progress={{ completed: 3, total: 4 }}
            executiveSummary="M3/4 — CoW snapshots <10ms on APFS, Btrfs, ZFS, and ReFS"
            inputState="normal"
            status="running"
            activity={[
              {
                text: 'ah agent followers run -- cargo nextest run --workspace',
                type: 'tool',
                elapsed: '25s',
              },
              {
                text: 'crates/ah-cow/src/apfs_clone.rs (+38 -6)',
                type: 'file_edit',
                elapsed: '3m',
              },
              {
                text: 'Inspecting macOS Seatbelt & Windows AppContainer profiles',
                type: 'read',
                elapsed: '6m',
              },
            ]}
            onStop={() => console.log('Stop')}
          />
          <TaskCard
            taskId="t7"
            title="[Marketing] Live Fleet Telemetry SVG & Dogfooding Benchmarks"
            agentName="Claude Sonnet 4.6"
            progress={{ completed: 2, total: 2 }}
            executiveSummary="Completed — 25,840 commits & 13,590 tests indexed across 90 repos"
            inputState="normal"
            status="completed"
            activity={[]}
          />
          <TaskCard
            taskId="t8"
            title="[Legal & Security] Adversarial 18-Lens Cross-Vendor Spec Audit"
            agentName="Claude Opus 4.6"
            currentMilestone="Cross-Vendor Review"
            progress={{ completed: 4, total: 5 }}
            executiveSummary="M4/5 — Claude, Codex & Gemini auditing GDPR DPA & sandbox bounds"
            inputState="normal"
            status="running"
            activity={[
              {
                text: 'Synthesizing 18 review lenses across 3 model vendors',
                type: 'thinking',
                elapsed: '12s',
              },
              {
                text: 'ah review --lenses security,compliance,goal-adherence',
                type: 'tool',
                elapsed: '1m',
              },
              { text: 'specs/Security-Execution-Boundaries.md', type: 'read', elapsed: '4m' },
            ]}
            onStop={() => console.log('Stop')}
          />
        </div>
      )}
      filters={{
        repos: mockRepoFilters,
        selectedRepo: repoFilter(),
        onRepoChange: setRepoFilter,
        statuses: mockStatusFilters,
        selectedStatus: statusFilter(),
        onStatusChange: setStatusFilter,
      }}
      autoInbox={false}
      onToggleAutoInbox={() => console.log('Toggle auto-inbox')}
      onNewDraft={() => console.log('New draft')}
    />
  );
};

// =============================================================================
// Event-to-card rendering
// =============================================================================

/** Agent model name shown as sender in card headers. */
const agentName = 'Opus 4.7';

/**
 * Renders a TimelineEntry (grouped events) as the appropriate card component.
 * This is the view-layer mapping from API events → card components,
 * mirroring what the real app does via ViewModels.
 */
function renderTimelineEntry(entry: TimelineEntry, _index: number): JSX.Element {
  const ts = formatEventTimestamp(entry.ts);

  switch (entry.type) {
    case 'user_input': {
      const event = entry.events[0] as SessionUserInputEvent;
      return (
        <UserCard
          content={event.content}
          inputType={event.input_type}
          {...(event.user_name ? { userName: event.user_name } : {})}
          isConfirmed={true}
          timestamp={ts}
        />
      );
    }
    case 'thinking': {
      const event = entry.events[0] as ThinkingEvent;
      return <ThoughtCard thought={event.thought} timestamp={ts} senderName={agentName} />;
    }
    case 'read_group': {
      const files = (entry.events as SessionFileReadEvent[]).map(e => ({
        path: e.file_path,
        startLine: e.start_line ?? 1,
        endLine: e.end_line ?? 0,
      }));
      return <ReadCard files={files} timestamp={ts} senderName={agentName} />;
    }
    case 'edit_group': {
      const files = (entry.events as FileEditEvent[]).map(e => ({
        path: e.file_path,
        linesAdded: e.lines_added ?? 0,
        linesRemoved: e.lines_removed ?? 0,
      }));
      return <EditedCard files={files} timestamp={ts} senderName={agentName} />;
    }
    case 'tool_execution': {
      const event = entry.events[0] as ToolExecutionEvent;
      const command = (event.tool_args['command'] as string | undefined) ?? event.tool_name;
      return (
        <RanCard
          command={command}
          exitCode={event.exit_code ?? 0}
          {...(event.tool_output ? { output: event.tool_output } : {})}
          timestamp={ts}
          senderName={agentName}
          {...(event.pipeline_stages
            ? {
                pipelineStages: event.pipeline_stages.map(s => ({
                  command: s.command,
                  exitCode: s.exit_code,
                  outputBytes: s.output_bytes,
                  skipped: s.skipped,
                })),
              }
            : {})}
        />
      );
    }
    default:
      return <></>;
  }
}

/** Pre-computed timeline entries from the fixture events. */
const timelineEntries = groupEventsForTimeline(mockEvents);

const TaskDetailsContent = (props: {
  session: SessionCardViewProps;
  isTaskListVisible: boolean;
  isFilesVisible: boolean;
  /** Position where InstructionsCard is inserted (null = bottom) */
  branchPosition?: number | null;
  /** Callback when branch is clicked */
  onBranch?: (pos: number) => void;
  /** Whether to show the hero card */
  showHero?: boolean;
  /** Whether to show the output inspector modal on the pipeline RanCard */
  showOutputInspector?: boolean;
}) => {
  const [isFileListOpen, setFileListOpen] = createSignal(false);
  const [isFileListPinned, setFileListPinned] = createSignal(false);

  // Scroll shadow state
  const [scrollTop, setScrollTop] = createSignal(0);
  const [scrollHeight, setScrollHeight] = createSignal(0);
  const [clientHeight, setClientHeight] = createSignal(0);

  const canScrollUp = () => scrollTop() > 0;
  const canScrollDown = () => scrollTop() + clientHeight() < scrollHeight() - 1;

  const handleScroll = (e: Event) => {
    const el = e.currentTarget as HTMLDivElement;
    setScrollTop(el.scrollTop);
    setScrollHeight(el.scrollHeight);
    setClientHeight(el.clientHeight);
  };

  // Refs for each file's diff section, keyed by file path
  const fileRefs: Record<string, HTMLElement | undefined> = {};
  let diffScrollContainer: HTMLDivElement | undefined;

  const filteredFiles = () => mockModifiedFiles;

  const scrollToFile = (path: string) => {
    const el = fileRefs[path];
    if (el && diffScrollContainer) {
      el.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  };

  const showHero = () => props.showHero !== false;
  const branchPos = () => props.branchPosition ?? null;

  const handleBranch = (pos: number) => {
    props.onBranch?.(pos);
  };

  const layout = () =>
    new TaskDetailsLayoutVM({
      initialTaskListVisible: props.isTaskListVisible,
      initialFilesVisible: props.isFilesVisible,
    });

  return (
    <TaskDetailsShell
      testId="task-details"
      layout={layout()}
      taskList={
        <>
          <div class="p-2">
            <button class="w-full flex items-center justify-center gap-2 px-3 py-2 rounded-lg bg-transparent border border-brand/15 text-brand/60 text-xs font-medium hover:bg-brand/10 hover:text-brand hover:border-brand/30 transition-colors cursor-pointer">
              <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M12 4v16m8-8H4"
                />
              </svg>
              New Task
            </button>
          </div>
          <div class="flex-1 overflow-y-auto p-2 space-y-0.5">
            <For each={mockTaskList}>
              {task => <TaskListItem {...task} onClick={id => console.log('Select task:', id)} />}
            </For>
          </div>
        </>
      }
      center={
        <>
          {/* Activity timeline with fork insertion points */}
          <div class="relative flex-1">
            <div class="absolute inset-0 overflow-y-auto" onScroll={handleScroll}>
              <div>
                <For each={timelineEntries}>
                  {(entry, index) => (
                    <>
                      {renderTimelineEntry(entry, index())}
                      {/* Insert InstructionsCard at branch position */}
                      <Show when={branchPos() === index()}>
                        <div class="border-y border-yellow-500/30 bg-yellow-500/5 p-4">
                          <InstructionsCard
                            onSubmit={text => console.log('Fork submit:', text)}
                            onStop={() => console.log('Stop')}
                            showModelSelector={true}
                            availableModels={mockAvailableModels}
                            selectedModels={[{ model: 'Claude Opus 4.6', count: 1 }]}
                            onModelsChange={s => console.log('Models:', s)}
                            isForkMode={true}
                            contextUsagePercent={42}
                            placeholder="Enter instructions for this branch..."
                          />
                        </div>
                      </Show>
                      {/* Branch insertion point (dimmed after fork) */}
                      <Show when={branchPos() === null || index() < (branchPos() ?? Infinity)}>
                        <BranchInsertionPoint position={index()} onBranch={handleBranch} />
                      </Show>
                    </>
                  )}
                </For>
              </div>
            </div>
            {/* Scroll shadow — top */}
            <div
              class={`pointer-events-none absolute top-0 inset-x-0 h-8 bg-gradient-to-b from-surface-overlay to-transparent transition-opacity duration-200 z-10 ${canScrollUp() ? 'opacity-100' : 'opacity-0'}`}
              aria-hidden="true"
            />
            {/* Scroll shadow — bottom */}
            <div
              class={`pointer-events-none absolute bottom-0 inset-x-0 h-8 bg-gradient-to-t from-surface-overlay to-transparent transition-opacity duration-200 z-10 ${canScrollDown() ? 'opacity-100' : 'opacity-0'}`}
              aria-hidden="true"
            />
          </div>
          {/* Active card: always docked above InstructionsCard, outside scroll area */}
          <Show when={showHero()}>
            <div>
              <HeroCard elapsedMs={45000} isRunning={true} onStop={() => {}}>
                <RanCard
                  command={
                    (mockActiveEvent.tool_args['command'] as string | undefined) ??
                    mockActiveEvent.tool_name
                  }
                  exitCode={mockActiveEvent.exit_code ?? 0}
                  timestamp={formatEventTimestamp(mockActiveEvent.ts)}
                  senderName={agentName}
                />
              </HeroCard>
            </div>
          </Show>
          {/* Instructions card: at bottom when not branched */}
          <Show when={branchPos() === null}>
            <div class="relative z-20 border-t border-white/[0.04] bg-surface-overlay/50 p-3 overflow-visible">
              <InstructionsCard
                onSubmit={text => console.log('Submit:', text)}
                onStop={() => console.log('Stop')}
                showModelSelector={true}
                availableModels={mockAvailableModels}
                selectedModels={[{ model: 'Claude Opus 4.6', count: 1 }]}
                onModelsChange={s => console.log('Models:', s)}
                isProcessing={showHero()}
                contextUsagePercent={42}
                placeholder="Send follow-up instructions..."
              />
            </div>
          </Show>
        </>
      }
      files={
        <>
          {/* Diff header with clickable file summary */}
          <div class="sticky top-0 z-20 border-b border-white/[0.04] bg-surface-page px-4 py-3">
            <div class="flex items-center justify-between">
              <h2 class="text-base font-medium text-heading">{props.session.prompt}</h2>
              <span class="text-xs text-orange-400/80">● running</span>
            </div>
            {/* Clickable diff summary — opens file list popup */}
            <div class="relative mt-2">
              <button
                class="flex items-center gap-4 text-xs font-mono text-secondary hover:text-primary transition-colors cursor-pointer"
                onClick={() => setFileListOpen(v => !v)}
                title="Click to show changed files"
              >
                <span class="hover:underline hover:decoration-dotted hover:underline-offset-2">
                  {mockModifiedFiles.length} files changed
                </span>
                <span class="text-status-success">
                  +{mockModifiedFiles.reduce((sum, f) => sum + f.linesAdded, 0)}
                </span>
                <span class="text-status-error">
                  -{mockModifiedFiles.reduce((sum, f) => sum + f.linesRemoved, 0)}
                </span>
                <svg
                  class={`w-3 h-3 transition-transform duration-150 ${isFileListOpen() ? 'rotate-180' : ''}`}
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M19 9l-7 7-7-7"
                  />
                </svg>
              </button>

              {/* File list popup */}
              <Show when={isFileListOpen()}>
                <div
                  class={`
                    ${isFileListPinned() ? '' : 'absolute left-0 right-0 z-30 shadow-lg shadow-black/30'}
                    mt-2 rounded-lg border border-bdr bg-surface-overlay
                  `}
                >
                  {/* Pin toggle */}
                  <div class="flex items-center justify-between px-3 py-2 border-b border-bdr">
                    <span class="text-[10px] text-muted uppercase tracking-wide font-bold">
                      Changed files
                    </span>
                    <button
                      onClick={() => setFileListPinned(v => !v)}
                      class={`p-1 rounded transition-colors cursor-pointer ${isFileListPinned() ? 'text-brand' : 'text-muted hover:text-primary'}`}
                      title={isFileListPinned() ? 'Unpin file list' : 'Pin file list'}
                    >
                      <svg
                        class="w-3.5 h-3.5"
                        fill={isFileListPinned() ? 'currentColor' : 'none'}
                        stroke="currentColor"
                        viewBox="0 0 24 24"
                      >
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M5 5a2 2 0 012-2h10a2 2 0 012 2v16l-7-3.5L5 21V5z"
                        />
                      </svg>
                    </button>
                  </div>
                  {/* Compact file list */}
                  <div class="py-1">
                    <For each={filteredFiles()}>
                      {file => (
                        <button
                          class="w-full flex items-center justify-between px-3 py-1.5 text-xs font-mono text-secondary hover:text-primary hover:bg-surface-hover transition-colors cursor-pointer"
                          onClick={() => {
                            scrollToFile(file.path);
                            if (!isFileListPinned()) setFileListOpen(false);
                          }}
                        >
                          <span class="flex items-center gap-2 min-w-0">
                            <span
                              class={`w-1.5 h-1.5 rounded-full flex-shrink-0 ${
                                file.status === 'added'
                                  ? 'bg-status-success'
                                  : file.status === 'deleted'
                                    ? 'bg-status-error'
                                    : 'bg-status-warning'
                              }`}
                            />
                            <span class="truncate">{file.path}</span>
                          </span>
                          <span class="flex-shrink-0 ml-2">
                            <span class="text-status-success">+{file.linesAdded}</span>{' '}
                            <span class="text-status-error">-{file.linesRemoved}</span>
                          </span>
                        </button>
                      )}
                    </For>
                  </div>
                </div>
              </Show>
            </div>
          </div>
          {/* Unified diff view */}
          <div class="flex-1 overflow-y-auto" ref={diffScrollContainer}>
            <For each={filteredFiles()}>
              {(file, index) => (
                <div
                  ref={el => {
                    fileRefs[file.path] = el;
                  }}
                >
                  <FileDiff
                    file={file}
                    index={index()}
                    totalFiles={filteredFiles().length}
                    onNavigate={(direction, currentIndex) => {
                      const files = filteredFiles();
                      const targetIdx =
                        direction === 'next'
                          ? Math.min(currentIndex + 1, files.length - 1)
                          : Math.max(currentIndex - 1, 0);
                      scrollToFile(files[targetIdx]!.path);
                    }}
                    diffContent={mockFileDiffs[file.path] ?? ''}
                  />
                </div>
              )}
            </For>
          </div>
        </>
      }
    />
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
/** Agent Harbor Dashboard — main page with InstructionsCard, filters, and session grid. */
export const DashboardPage: Story = {
  render: () => {
    const mockDrafts: DraftCardViewProps[] = [
      createDraftViewProps({
        draftId: 'draft-1',
        prompt:
          'Coordinate Q4 Enterprise Launch: finalize SOC 2 Secret Shielding audit, publish competitor battlecards, reconcile Q3 cloud compute ledger, and review enterprise MSA redlines',
        agentSelections: [
          { model: 'Claude Opus 4.6', instances: 4 },
          { model: 'Codex', instances: 2 },
          { model: 'Gemini 2.5 Pro', instances: 2 },
        ],
        selectedRepository: {
          id: '1',
          name: 'agent-harbor',
          url: 'https://github.com/agent-harbor/agent-harbor.git',
        },
        selectedBranch: 'agents',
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

// Default live agents shown in the task-details breadcrumb pill: the
// Manager (always present) plus the leaf sessions currently running for
// the OAuth2 task — three parallel reviewers (security, test, goal).
const _defaultActiveAgents: ActiveAgent[] = [
  { id: 'mgr-1', role: 'manager', label: 'Manager — OAuth2 task', status: 'running' },
  { id: 'rev-sec', role: 'reviewer', label: 'Security Review', status: 'running' },
  { id: 'rev-test', role: 'reviewer', label: 'Test Integrity Review', status: 'running' },
  { id: 'rev-goal', role: 'reviewer', label: 'Goal Adherence Review', status: 'running' },
];

/**
 * Shared breadcrumb bar for task details pages.
 *
 * Composes the existing path chrome (workspace → task title → fork name →
 * progress) with the **live agents row + Manager chevron + popup**
 * appended at the tail. The chevron toggles a popup hosting an
 * InstructionsCard targeted at the Manager.
 */
const TaskDetailsBreadcrumbs = (props: {
  onProgressClick?: () => void;
  /** Override the live agents (used by the stress-test story). */
  activeAgents?: ActiveAgent[];
  /** Force the manager popup open at mount (for screenshot stories). */
  initialPopupOpen?: boolean;
}) => {
  const agents = () => props.activeAgents ?? _defaultActiveAgents;
  const [focusedId, setFocusedId] = createSignal('rev-sec');
  const [isManagerOpen, setIsManagerOpen] = createSignal(props.initialPopupOpen ?? false);

  return (
    <div class="flex flex-1 min-w-0 items-center gap-1.5">
      {/* Workspace */}
      <button
        onClick={() => console.log('Back to workspace')}
        class="flex flex-shrink-0 items-center gap-1 px-1.5 py-1 rounded text-secondary hover:text-heading hover:bg-surface-hover transition-colors text-xs"
      >
        <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M3 7v10a2 2 0 002 2h14a2 2 0 002-2V9a2 2 0 00-2-2h-6l-2-2H5a2 2 0 00-2 2z"
          />
        </svg>
        <span class="truncate max-w-[100px]">agent-harbor</span>
      </button>
      <svg
        class="w-3 h-3 text-muted flex-shrink-0"
        fill="none"
        stroke="currentColor"
        viewBox="0 0 24 24"
      >
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
      </svg>
      {/* Task description — the ELASTIC element. Shrinks first under pressure. */}
      <span
        class="min-w-0 flex-1 truncate text-xs text-primary"
        title="Implement OAuth2 authentication with refresh tokens"
      >
        Implement OAuth2 authentication with refresh tokens
      </span>
      {/* Copy branch */}
      <button
        onClick={() => navigator.clipboard.writeText('feature/oauth2-auth')}
        class="flex-shrink-0 text-muted hover:text-primary cursor-pointer p-0.5 rounded hover:bg-surface-hover/50 transition-colors"
        title="Copy branch: feature/oauth2-auth"
      >
        <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"
          />
        </svg>
      </button>
      <svg
        class="w-3 h-3 text-muted flex-shrink-0"
        fill="none"
        stroke="currentColor"
        viewBox="0 0 24 24"
      >
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
      </svg>
      {/* Fork name (plain text, no dropdown) */}
      <span class="flex-shrink-0 max-w-[120px] truncate text-xs font-medium text-cyan-300/70">
        Claude Opus 4.6
      </span>
      {/* Clickable progress bar — opens TaskProgressViewer */}
      <button
        onClick={() => props.onProgressClick?.()}
        class="ml-1 flex flex-shrink-0 cursor-pointer items-center gap-1 group"
        title="Click to view milestones & sessions"
      >
        <div class="w-14 h-1 bg-white/[0.08] rounded-full overflow-hidden group-hover:bg-white/[0.12] transition-colors">
          <div class="h-full bg-blue-400/50 rounded-full" style={{ width: '40%' }} />
        </div>
        <span class="text-[9px] text-muted/70 font-mono group-hover:text-primary transition-colors">
          2/5
        </span>
      </button>

      {/*
        Live agents row + Manager chevron + popup.
        Rendered via the production SessionBreadcrumbs in
        `activeAgents`-only mode (we pass an empty sessionPath so its own
        path rendering is suppressed — only the trailing pill renders).
      */}
      <SessionBreadcrumbs
        workspaceName=""
        sessionPath={[]}
        onNavigate={() => {}}
        onWorkspaceClick={() => {}}
        activeAgents={agents()}
        focusedAgentId={focusedId()}
        isManagerPopupOpen={isManagerOpen()}
        onFocusAgent={id => setFocusedId(id)}
        onToggleManagerPopup={() => setIsManagerOpen(v => !v)}
        onCloseManagerPopup={() => setIsManagerOpen(false)}
        renderManagerPopup={() => {
          const mgr = agents().find(a => a.role === 'manager');
          if (!mgr) return null;
          return (
            <>
              <ManagerPopupHeader managerAgent={mgr} onClose={() => setIsManagerOpen(false)} />
              <div class="p-2">
                <InstructionsCard
                  onSubmit={text => {
                    console.log('[Storybook] Submit to Manager:', text);
                    setIsManagerOpen(false);
                  }}
                  onStop={() => console.log('[Storybook] Stop Manager')}
                  showModelSelector={true}
                  availableModels={mockAvailableModels}
                  selectedModels={[{ model: 'Claude Opus 4.6', count: 1 }]}
                  onModelsChange={s => console.log('Manager models:', s)}
                  contextUsagePercent={28}
                  placeholder="Message the Manager. Supports @file and /workflow autocomplete, drag-drop attachments, model override."
                />
              </div>
            </>
          );
        }}
      />
    </div>
  );
};

const mockMilestones: Milestone[] = [
  {
    id: 'M0',
    title: 'Environment Setup',
    status: 'completed',
    completedAt: '2026-04-24',
    deliverables: [
      { text: 'Project scaffolding', done: true },
      { text: 'CI pipeline', done: true },
    ],
  },
  {
    id: 'M1',
    title: 'User Authentication',
    status: 'completed',
    completedAt: '2026-04-24',
    deliverables: [
      { text: 'OAuth2 login', done: true },
      { text: 'Session management', done: true },
    ],
  },
  {
    id: 'M2',
    title: 'Rate Limiting',
    status: 'in_progress',
    dependsOn: ['M1'],
    deliverables: [
      { text: 'Token bucket', done: true },
      { text: 'Redis backend', done: false },
      { text: 'Per-endpoint config', done: false },
    ],
  },
  {
    id: 'M3',
    title: 'API Documentation',
    status: 'planned',
    dependsOn: ['M2'],
    deliverables: [{ text: 'OpenAPI spec', done: false }],
  },
  {
    id: 'M4',
    title: 'Deployment',
    status: 'planned',
    dependsOn: ['M3'],
    deliverables: [
      { text: 'Docker setup', done: false },
      { text: 'CI/CD pipeline', done: false },
    ],
  },
];

/** Task details view with agent activity and diff viewer (3-column layout). */
export const TaskDetailsPage: Story = {
  render: () => {
    const [isTaskListVisible, setTaskListVisible] = createSignal(true);
    const [isFilesVisible, setFilesVisible] = createSignal(true);
    const [showProgress, setShowProgress] = createSignal(false);
    const [branchPos, setBranchPos] = createSignal<number | null>(null);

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
      <AppPageLayout
        headerLeft={
          <TaskDetailsSidebarToggleButton
            side="left"
            active={isTaskListVisible()}
            onClick={() => setTaskListVisible(v => !v)}
          />
        }
        headerCenter={
          <>
            <TaskDetailsBreadcrumbs onProgressClick={() => setShowProgress(true)} />
            <StartingPointSummary
              summary={buildTaskDetailsStartingPointSummary(mockSession)}
              class="flex-shrink"
            />
            <StartingPointMaintenanceStatus
              status={buildTaskDetailsStartingPointMaintenanceStatus({
                session: mockSession,
                status: mockBranchMaintenanceStatus,
              })}
              class="flex-shrink"
            />
            <StartingPointImageGcStatus
              status={buildTaskDetailsStartingPointImageGcStatus(mockStartingPointImageGcStatus)}
              class="flex-shrink"
            />
          </>
        }
        headerRight={
          <TaskDetailsSidebarToggleButton
            side="right"
            active={isFilesVisible()}
            onClick={() => setFilesVisible(v => !v)}
          />
        }
      >
        <TaskProgressViewer
          isOpen={showProgress()}
          onClose={() => setShowProgress(false)}
          taskName="Implement OAuth2 authentication"
          milestones={mockMilestones}
          currentMilestone="M2"
          sessions={_mockTaskSessions}
          currentSessionId="sup"
          onNavigate={id => console.log('Navigate:', id)}
        />
        <TaskDetailsContent
          session={session}
          isTaskListVisible={isTaskListVisible()}
          isFilesVisible={isFilesVisible()}
          branchPosition={branchPos()}
          onBranch={pos => setBranchPos(pos)}
        />
      </AppPageLayout>
    );
  },
};

/**
 * Task details page with the **Manager popup open**.
 *
 * Shows the purple chevron next to the Manager (MG) avatar rotated open and
 * the InstructionsCard popup anchored beneath the breadcrumb. Press Esc to
 * dismiss, or click outside the popup.
 */
export const TaskDetailsManagerPopupOpen: Story = {
  render: () => {
    const [isTaskListVisible, setTaskListVisible] = createSignal(true);
    const [isFilesVisible, setFilesVisible] = createSignal(true);
    const [showProgress, setShowProgress] = createSignal(false);
    const [branchPos, setBranchPos] = createSignal<number | null>(null);

    const session = createSessionViewProps({
      sessionId: 'session-detail',
      prompt: 'Implement OAuth2 authentication with refresh token rotation',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2',
      activityLines: [
        'Thoughts: Planning OAuth2 implementation',
        'Tool usage: read src/auth/index.ts',
      ],
      canStop: true,
      canCancel: true,
    });

    return (
      <AppPageLayout
        headerLeft={
          <button
            onClick={() => setTaskListVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isTaskListVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle task list"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="9" y1="3" x2="9" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
        headerCenter={
          <TaskDetailsBreadcrumbs onProgressClick={() => setShowProgress(true)} initialPopupOpen />
        }
        headerRight={
          <button
            onClick={() => setFilesVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isFilesVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle files panel"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="15" y1="3" x2="15" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
      >
        <TaskProgressViewer
          isOpen={showProgress()}
          onClose={() => setShowProgress(false)}
          taskName="Implement OAuth2 authentication"
          milestones={mockMilestones}
          currentMilestone="M2"
          sessions={_mockTaskSessions}
          currentSessionId="sup"
          onNavigate={id => console.log('Navigate:', id)}
        />
        <TaskDetailsContent
          session={session}
          isTaskListVisible={isTaskListVisible()}
          isFilesVisible={isFilesVisible()}
          branchPosition={branchPos()}
          onBranch={pos => setBranchPos(pos)}
        />
      </AppPageLayout>
    );
  },
};

/**
 * Task details page with **8 concurrent agents** — coordinator + 5 reviewers
 * + a research session. The breadcrumb title visibly truncates first to
 * keep the live-agents pill and the manager chevron in frame. Resize the
 * Storybook canvas to see the title shrink further.
 */
export const TaskDetailsManyAgentsNarrow: Story = {
  render: () => {
    const [isTaskListVisible, setTaskListVisible] = createSignal(true);
    const [isFilesVisible, setFilesVisible] = createSignal(true);
    const [showProgress, setShowProgress] = createSignal(false);
    const [branchPos, setBranchPos] = createSignal<number | null>(null);

    const session = createSessionViewProps({
      sessionId: 'session-detail',
      prompt: 'Implement OAuth2 authentication with refresh token rotation',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2',
      activityLines: ['Many parallel agents are running…'],
      canStop: true,
      canCancel: true,
    });

    const manyAgents: ActiveAgent[] = [
      { id: 'mgr-1', role: 'manager', label: 'Manager — Mega-refactor', status: 'running' },
      { id: 'coord', role: 'coordinator', label: 'Coordinator', status: 'running' },
      { id: 'r1', role: 'reviewer', label: 'Security Review', status: 'running' },
      { id: 'r2', role: 'reviewer', label: 'Test Integrity Review', status: 'running' },
      { id: 'r3', role: 'reviewer', label: 'Goal Adherence Review', status: 'running' },
      { id: 'r4', role: 'reviewer', label: 'Style/Lint Review', status: 'running' },
      { id: 'r5', role: 'reviewer', label: 'Perf Review', status: 'running' },
      { id: 'res', role: 'research', label: 'WebAuthn Research', status: 'running' },
    ];

    return (
      <AppPageLayout
        headerLeft={
          <button
            onClick={() => setTaskListVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isTaskListVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle task list"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="9" y1="3" x2="9" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
        headerCenter={
          <TaskDetailsBreadcrumbs
            onProgressClick={() => setShowProgress(true)}
            activeAgents={manyAgents}
          />
        }
        headerRight={
          <button
            onClick={() => setFilesVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isFilesVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle files panel"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="15" y1="3" x2="15" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
      >
        <TaskProgressViewer
          isOpen={showProgress()}
          onClose={() => setShowProgress(false)}
          taskName="Implement OAuth2 authentication"
          milestones={mockMilestones}
          currentMilestone="M2"
          sessions={_mockTaskSessions}
          currentSessionId="sup"
          onNavigate={id => console.log('Navigate:', id)}
        />
        <TaskDetailsContent
          session={session}
          isTaskListVisible={isTaskListVisible()}
          isFilesVisible={isFilesVisible()}
          branchPosition={branchPos()}
          onBranch={pos => setBranchPos(pos)}
        />
      </AppPageLayout>
    );
  },
  parameters: {
    viewport: { defaultViewport: 'tablet' },
  },
};

/** Task details with left sidebar (task list) collapsed. */
export const TaskDetailsLeftCollapsed: Story = {
  render: () => {
    const [isTaskListVisible, setTaskListVisible] = createSignal(false);
    const [isFilesVisible, setFilesVisible] = createSignal(true);
    const [branchPos, setBranchPos] = createSignal<number | null>(null);

    const session = createSessionViewProps({
      sessionId: 'session-detail',
      prompt: 'Implement OAuth2 authentication with refresh token rotation',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2',
      canStop: true,
      canCancel: true,
    });

    return (
      <AppPageLayout
        headerLeft={
          <button
            onClick={() => setTaskListVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isTaskListVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle task list"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="9" y1="3" x2="9" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
        headerCenter={<TaskDetailsBreadcrumbs />}
        headerRight={
          <button
            onClick={() => setFilesVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isFilesVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle files panel"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="15" y1="3" x2="15" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
      >
        <TaskDetailsContent
          session={session}
          isTaskListVisible={isTaskListVisible()}
          isFilesVisible={isFilesVisible()}
          branchPosition={branchPos()}
          onBranch={pos => setBranchPos(pos)}
        />
      </AppPageLayout>
    );
  },
};

/** Task details with right sidebar (files/diff) collapsed. */
export const TaskDetailsRightCollapsed: Story = {
  render: () => {
    const [isTaskListVisible, setTaskListVisible] = createSignal(true);
    const [isFilesVisible, setFilesVisible] = createSignal(false);
    const [branchPos, setBranchPos] = createSignal<number | null>(null);

    const session = createSessionViewProps({
      sessionId: 'session-detail',
      prompt: 'Implement OAuth2 authentication with refresh token rotation',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2',
      canStop: true,
      canCancel: true,
    });

    return (
      <AppPageLayout
        headerLeft={
          <button
            onClick={() => setTaskListVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isTaskListVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle task list"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="9" y1="3" x2="9" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
        headerCenter={<TaskDetailsBreadcrumbs />}
        headerRight={
          <button
            onClick={() => setFilesVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isFilesVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle files panel"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="15" y1="3" x2="15" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
      >
        <TaskDetailsContent
          session={session}
          isTaskListVisible={isTaskListVisible()}
          isFilesVisible={isFilesVisible()}
          branchPosition={branchPos()}
          onBranch={pos => setBranchPos(pos)}
        />
      </AppPageLayout>
    );
  },
};

/** Task details with only center panel visible (both sidebars collapsed). */
export const TaskDetailsCenterOnly: Story = {
  render: () => {
    const [isTaskListVisible, setTaskListVisible] = createSignal(false);
    const [isFilesVisible, setFilesVisible] = createSignal(false);
    const [branchPos, setBranchPos] = createSignal<number | null>(null);

    const session = createSessionViewProps({
      sessionId: 'session-detail',
      prompt: 'Implement OAuth2 authentication with refresh token rotation',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2',
      canStop: true,
      canCancel: true,
    });

    return (
      <AppPageLayout
        headerLeft={
          <button
            onClick={() => setTaskListVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isTaskListVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle task list"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="9" y1="3" x2="9" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
        headerCenter={<TaskDetailsBreadcrumbs />}
        headerRight={
          <button
            onClick={() => setFilesVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isFilesVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle files panel"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="15" y1="3" x2="15" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
      >
        <TaskDetailsContent
          session={session}
          isTaskListVisible={isTaskListVisible()}
          isFilesVisible={isFilesVisible()}
          branchPosition={branchPos()}
          onBranch={pos => setBranchPos(pos)}
        />
      </AppPageLayout>
    );
  },
};

/** Task details with branch-here InstructionsCard inserted at position 3. */
export const TaskDetailsBranchHere: Story = {
  render: () => {
    const [isTaskListVisible, setTaskListVisible] = createSignal(false);
    const [isFilesVisible, setFilesVisible] = createSignal(true);
    const [branchPos, setBranchPos] = createSignal<number | null>(3);

    const session = createSessionViewProps({
      sessionId: 'session-detail',
      prompt: 'Implement OAuth2 authentication with refresh token rotation',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2',
      canStop: true,
      canCancel: true,
    });

    return (
      <AppPageLayout
        headerLeft={
          <button
            onClick={() => setTaskListVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isTaskListVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle task list"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="9" y1="3" x2="9" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
        headerCenter={<TaskDetailsBreadcrumbs />}
        headerRight={
          <button
            onClick={() => setFilesVisible(v => !v)}
            class={`p-1.5 rounded transition-colors cursor-pointer ${isFilesVisible() ? 'text-brand' : 'text-muted hover:text-primary'}`}
            title="Toggle files panel"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="15" y1="3" x2="15" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
      >
        <TaskDetailsContent
          session={session}
          isTaskListVisible={isTaskListVisible()}
          isFilesVisible={isFilesVisible()}
          branchPosition={branchPos()}
          onBranch={pos => setBranchPos(pos)}
          showHero={false}
        />
      </AppPageLayout>
    );
  },
};

/** Task details with output inspector modal visible over the page. */
export const TaskDetailsOutputInspector: Story = {
  render: () => {
    const [isOpen, setIsOpen] = createSignal(true);

    const inspectorLines: OutputLine[] = [
      {
        content: '4:export async function authenticate(config: AuthConfig): Promise<Token> {',
        isStderr: false,
      },
      {
        content: '14:      const refreshed = await refreshToken(existing.refreshToken, config);',
        isStderr: false,
      },
      { content: '22:  const response = await fetch(config.tokenUrl, {', isStderr: false },
      { content: '32:  const token = await createToken(response);', isStderr: false },
      { content: '33:  await tokenStore.save(token);', isStderr: false },
    ];

    const session = createSessionViewProps({
      sessionId: 'session-detail',
      prompt: 'Implement OAuth2 authentication with refresh token rotation',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2',
      canStop: true,
      canCancel: true,
    });

    return (
      <AppPageLayout>
        <TaskDetailsContent session={session} isTaskListVisible={false} isFilesVisible={false} />
        <OutputInspectionModal
          isOpen={isOpen()}
          onClose={() => setIsOpen(false)}
          command="cat src/auth/oauth2.ts | grep -n 'async' | head -5"
          lines={inspectorLines}
          totalBytes={186}
          exitCode={0}
        />
      </AppPageLayout>
    );
  },
};

/** New Task page — fresh center column with InstructionsCard for creating a new task. */
export const NewTaskPage: Story = {
  render: () => {
    return (
      <AppPageLayout
        headerLeft={
          <button
            class="p-1.5 rounded transition-colors cursor-pointer text-brand"
            title="Toggle task list"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="9" y1="3" x2="9" y2="21" stroke-width="1.5" />
            </svg>
          </button>
        }
        headerCenter={
          <SessionBreadcrumbs
            workspaceName="agent-harbor-webui"
            sessionPath={[]}
            onNavigate={() => {}}
            onWorkspaceClick={() => console.log('Back to workspace')}
          />
        }
      >
        <div class="flex h-full bg-surface-page" data-testid="new-task-page">
          {/* LEFT: Task list with New Task button */}
          <div class="w-72 flex-shrink-0 flex flex-col border-r border-bdr bg-surface-overlay">
            <div class="p-2">
              <button class="w-full flex items-center justify-center gap-2 px-3 py-2 rounded-lg bg-brand/10 border border-brand/30 text-brand text-xs font-bold hover:bg-brand/20 transition-colors cursor-pointer">
                <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M12 4v16m8-8H4"
                  />
                </svg>
                New Task
              </button>
            </div>
            <div class="flex-1 overflow-y-auto p-2 space-y-0.5">
              <For each={mockTaskList}>
                {task => (
                  <TaskListItem
                    {...task}
                    isSelected={false}
                    onClick={id => console.log('Select task:', id)}
                  />
                )}
              </For>
            </div>
          </div>

          {/* CENTER: Fresh InstructionsCard for new task */}
          <div class="flex-1 min-w-0 flex flex-col bg-surface-overlay px-6 pt-[10vh]">
            <div class="w-full max-w-[720px] mx-auto">
              <div class="mb-3 font-mono">
                <h2 class="text-sm font-semibold text-heading">New Task</h2>
              </div>
              {/* Taller textarea wrapper for new task context */}
              <style>{`.new-task-textarea textarea { min-height: 140px !important; }`}</style>
              <div class="new-task-textarea">
                <InstructionsCard
                  onSubmit={text => console.log('Submit new task:', text)}
                  availableModels={mockAvailableModels}
                  selectedModels={[]}
                  onModelsChange={s => console.log('Models:', s)}
                  placeholder="Describe your task in detail. The manager agent will select the appropriate repositories and branches..."
                />
              </div>
              {/* Contextual tips */}
              <div class="mt-4 space-y-2 text-[10px] text-muted font-mono">
                <p>
                  💡 The manager agent will automatically select repositories and branches based on
                  your description.
                </p>
                <p>
                  ⚙ Use the <span class="text-secondary">≡</span> button for advanced options
                  (sandbox, delivery, execution settings).
                </p>
                <p>
                  ⚔ Select an <span class="text-yellow-400">Arena</span> mode from the agent picker
                  to compare models head-to-head.
                </p>
              </div>
            </div>
          </div>
        </div>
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
// Harness Feature Mock Data
// =============================================================================

const mockContextFilesGrouped: ContextFilesGrouped = {
  agentsMd: [
    { path: 'AGENTS.md', contentHash: 'abc123', reason: 'agents_md' as const },
    { path: 'src/AGENTS.md', contentHash: 'def456', reason: 'agents_md' as const },
  ],
  referencedGuides: [
    { path: 'docs/auth-guide.md', contentHash: 'ghi789', reason: 'referenced_guide' as const },
  ],
  requested: [
    { path: 'src/auth/login.ts', contentHash: 'jkl012', reason: 'requested' as const },
    { path: 'src/auth/oauth2.ts', contentHash: 'mno345', reason: 'requested' as const },
    { path: 'src/auth/refresh.ts', contentHash: 'pqr678', reason: 'requested' as const },
    { path: 'tests/auth.test.ts', contentHash: 'stu901', reason: 'requested' as const },
  ],
};

const mockSubSessions: SubSessionInfo[] = [
  {
    id: 'sess-root',
    name: 'Implement OAuth2 authentication',
    depth: 0,
    parentId: null,
    hasChildren: true,
    createdAt: '2026-01-26T10:00:00Z',
  },
  {
    id: 'sess-impl-01',
    name: 'Token refresh implementation',
    depth: 1,
    parentId: 'sess-root',
    hasChildren: true,
    createdAt: '2026-01-26T10:05:00Z',
  },
  {
    id: 'sess-impl-02',
    name: 'PKCE flow integration',
    depth: 1,
    parentId: 'sess-root',
    hasChildren: false,
    createdAt: '2026-01-26T10:06:00Z',
  },
  {
    id: 'sess-test-01',
    name: 'Unit tests for refresh logic',
    depth: 2,
    parentId: 'sess-impl-01',
    hasChildren: false,
    createdAt: '2026-01-26T10:10:00Z',
  },
  {
    id: 'sess-test-02',
    name: 'Integration tests for token rotation',
    depth: 2,
    parentId: 'sess-impl-01',
    hasChildren: false,
    createdAt: '2026-01-26T10:12:00Z',
  },
];

const mockMilestoneData: MilestoneProgressResponse = {
  taskId: 'task-harness-01',
  files: [
    {
      path: '.milestones.org',
      title: 'OAuth2 Implementation',
      currentMilestone: 'M1',
      status: 'in_progress',
      lastUpdated: '2026-01-26T10:30:00Z',
      milestones: [
        {
          id: 'M0',
          title: 'Project setup and dependencies',
          status: 'completed',
          deliverables: { done: 3, total: 3 },
          verifications: { passing: 5, failing: 0, pending: 0 },
        },
        {
          id: 'M1',
          title: 'Token refresh with rotation',
          status: 'in_progress',
          deliverables: { done: 2, total: 4 },
          verifications: { passing: 3, failing: 1, pending: 2 },
        },
        {
          id: 'M2',
          title: 'PKCE flow and error handling',
          status: 'planned',
          deliverables: { done: 0, total: 5 },
          verifications: { passing: 0, failing: 0, pending: 4 },
        },
      ],
      summary: {
        totalMilestones: 3,
        completedMilestones: 1,
        progressPercent: 33,
        currentMilestoneTitle: 'Token refresh with rotation',
      },
    },
  ],
  pendingFeedback: [],
};

/**
 * Task details with ContextFilesPanel in the sidebar.
 *
 * Demonstrates the context files panel expanded with files grouped by reason,
 * alongside the standard ModifiedFiles list and activity timeline.
 */
const TaskDetailsWithContextFilesContent = (props: { session: SessionCardViewProps }) => {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');
  const [selectedFileIndex, setSelectedFileIndex] = createSignal(0);
  const { isDocked, registerHeroRef, undock } = useHeroCardDocking();

  const filteredFiles = () => {
    const filter = statusFilter();
    if (filter === 'all') return mockModifiedFiles;
    return mockModifiedFiles.filter(f => f.status === filter);
  };

  return (
    <div class="flex h-full bg-gray-950" data-testid="task-details-context-files">
      {/* Left sidebar */}
      <div class="flex w-80 flex-col border-r border-gray-800 bg-gray-900">
        <ModifiedFiles
          files={filteredFiles()}
          searchQuery={searchQuery()}
          onSearchChange={setSearchQuery}
          statusFilter={statusFilter()}
          onStatusFilterChange={setStatusFilter}
          onFileSelect={file => {
            const idx = mockModifiedFiles.findIndex(f => f.path === file.path);
            if (idx >= 0) setSelectedFileIndex(idx);
          }}
        />
        {/* Context Files Panel - expanded */}
        <ContextFilesPanel grouped={mockContextFilesGrouped} totalCount={7} />
        {/* Activity timeline */}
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
            <ThoughtCard
              thought="I'll start by reading the existing auth module and AGENTS.md for project conventions..."
              timestamp="10:23:15"
            />
            {/* Context update indicator */}
            <div class="flex items-center gap-2 px-3 py-1.5 text-xs text-cyan-400/70">
              <span class="h-px flex-1 bg-cyan-400/20" />
              <span>Context updated: +4 requested files</span>
              <span class="h-px flex-1 bg-cyan-400/20" />
            </div>
            <EditedCard
              files={[
                { path: 'src/auth/oauth2.ts', linesAdded: 25, linesRemoved: 3 },
                { path: 'src/config.ts', linesAdded: 5, linesRemoved: 1 },
              ]}
              timestamp="10:24:00"
            />
            <ThoughtCard
              thought="Now I need to add tests. Let me reference the auth-guide.md for testing conventions..."
              timestamp="10:25:30"
            />
            <EditedCard
              files={[{ path: 'tests/auth.test.ts', linesAdded: 120, linesRemoved: 0 }]}
              timestamp="10:26:00"
            />
          </div>
        </div>
        <div class="border-t border-gray-800 p-4" ref={registerHeroRef}>
          <HeroCard
            elapsedMs={120000}
            isRunning={true}
            onStop={() => {}}
            isDocked={isDocked()}
            onUndock={undock}
          >
            <RanCard command="cargo test --all-features" exitCode={-1} timestamp="10:26:30" />
          </HeroCard>
        </div>
      </div>

      {/* Main content */}
      <div class="flex-1 overflow-y-auto">
        <div class="sticky top-0 z-20 border-b border-gray-800 bg-gray-950 px-4 py-3">
          <div class="flex items-center justify-between">
            <h2 class="text-lg font-medium text-white">{props.session.prompt}</h2>
            <span class="text-sm text-orange-400">● running</span>
          </div>
        </div>
        <FileDiff
          file={mockModifiedFiles[selectedFileIndex()]!}
          index={selectedFileIndex()}
          totalFiles={mockModifiedFiles.length}
          onNavigate={(direction, currentIndex) => {
            if (direction === 'next' && currentIndex < mockModifiedFiles.length - 1) {
              setSelectedFileIndex(currentIndex + 1);
            } else if (direction === 'prev' && currentIndex > 0) {
              setSelectedFileIndex(currentIndex - 1);
            }
          }}
          diffContent={mockFileDiffs[mockModifiedFiles[selectedFileIndex()]!.path] ?? ''}
        />
      </div>
    </div>
  );
};

/**
 * Task details with harness-specific activity cards in the timeline.
 *
 * Shows orchestration, sub-agent, and delegation cards mixed with
 * standard thought/edit cards.
 */
const TaskDetailsWithHarnessEventsContent = (props: { session: SessionCardViewProps }) => {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');
  const [selectedFileIndex, setSelectedFileIndex] = createSignal(0);
  const { isDocked, registerHeroRef, undock } = useHeroCardDocking();

  const filteredFiles = () => {
    const filter = statusFilter();
    if (filter === 'all') return mockModifiedFiles;
    return mockModifiedFiles.filter(f => f.status === filter);
  };

  return (
    <div class="flex h-full bg-gray-950" data-testid="task-details-harness-events">
      {/* Left sidebar */}
      <div class="flex w-80 flex-col border-r border-gray-800 bg-gray-900">
        <ModifiedFiles
          files={filteredFiles()}
          searchQuery={searchQuery()}
          onSearchChange={setSearchQuery}
          statusFilter={statusFilter()}
          onStatusFilterChange={setStatusFilter}
          onFileSelect={file => {
            const idx = mockModifiedFiles.findIndex(f => f.path === file.path);
            if (idx >= 0) setSelectedFileIndex(idx);
          }}
        />
        {/* Activity timeline with harness events */}
        <div class="flex-1 overflow-y-auto p-4">
          <div class="flex items-center gap-2 mb-3">
            <div class="h-1.5 w-1.5 rounded-full bg-brand" />
            <h3 class="text-sm font-medium text-white">Agent Activity</h3>
          </div>
          <div class="space-y-0">
            <UserCard
              content="Implement OAuth2 with refresh token rotation across 3 sub-agents"
              inputType="text"
              isConfirmed={true}
              timestamp="10:22:00"
            />
            <OrchestrationActivityCard
              kind="session_created"
              description="Created implementation session for OAuth2 token refresh"
              targetSessionId="sess-impl-01"
              timestamp="10:22:05"
            />
            <ThoughtCard
              thought="Starting orchestration: delegating token refresh, PKCE flow, and test coverage to sub-agents..."
              timestamp="10:22:10"
            />
            <DelegationActivityCard
              kind="started"
              description="Delegating OAuth2 implementation to specialized agents"
              activeSubAgents={3}
              totalSubAgents={3}
              timestamp="10:22:15"
            />
            <SubAgentActivityCard
              subAgentId="sess-impl-01"
              parentSessionId="sess-root"
              latestActivity="tool_use: Running cargo test --lib auth::refresh"
              timestamp="10:23:00"
            />
            <EditedCard
              files={[{ path: 'src/auth/oauth2.ts', linesAdded: 25, linesRemoved: 3 }]}
              timestamp="10:23:30"
            />
            <SubAgentActivityCard
              subAgentId="sess-impl-02"
              parentSessionId="sess-root"
              latestActivity="file_edit: Writing PKCE challenge generation"
              timestamp="10:23:45"
            />
            <DelegationActivityCard
              kind="step"
              description="2/3 agents active, 1 awaiting review"
              activeSubAgents={2}
              totalSubAgents={3}
              timestamp="10:24:00"
            />
            <ThoughtCard
              thought="Sub-agent sess-impl-01 completed token refresh. Reviewing output before merging..."
              timestamp="10:24:30"
            />
            <OrchestrationActivityCard
              kind="milestone_updated"
              description="M0 completed: Project setup and dependencies verified"
              timestamp="10:25:00"
            />
          </div>
        </div>
        <div class="border-t border-gray-800 p-4" ref={registerHeroRef}>
          <HeroCard
            elapsedMs={180000}
            isRunning={true}
            onStop={() => {}}
            isDocked={isDocked()}
            onUndock={undock}
          >
            <RanCard command="cargo test --all-features" exitCode={-1} timestamp="10:25:30" />
          </HeroCard>
        </div>
      </div>

      {/* Main content */}
      <div class="flex-1 overflow-y-auto">
        <div class="sticky top-0 z-20 border-b border-gray-800 bg-gray-950 px-4 py-3">
          <div class="flex items-center justify-between">
            <h2 class="text-lg font-medium text-white">{props.session.prompt}</h2>
            <div class="flex items-center gap-3">
              <span class="text-xs text-amber-400 bg-amber-400/10 px-2 py-0.5 rounded">
                Orchestrated
              </span>
              <span class="text-sm text-orange-400">● running</span>
            </div>
          </div>
        </div>
        <FileDiff
          file={mockModifiedFiles[selectedFileIndex()]!}
          index={selectedFileIndex()}
          totalFiles={mockModifiedFiles.length}
          onNavigate={(direction, currentIndex) => {
            if (direction === 'next' && currentIndex < mockModifiedFiles.length - 1) {
              setSelectedFileIndex(currentIndex + 1);
            } else if (direction === 'prev' && currentIndex > 0) {
              setSelectedFileIndex(currentIndex - 1);
            }
          }}
          diffContent={mockFileDiffs[mockModifiedFiles[selectedFileIndex()]!.path] ?? ''}
        />
      </div>
    </div>
  );
};

/**
 * Task details with sub-agent session tree navigation.
 *
 * Shows the SubSessionMenu in the sidebar for navigating between
 * session branches, with sub-agent wrapped events in the timeline.
 */
const TaskDetailsWithSubAgentTreeContent = (props: { session: SessionCardViewProps }) => {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');
  const [selectedFileIndex, setSelectedFileIndex] = createSignal(0);
  const [currentSessionId, setCurrentSessionId] = createSignal('sess-impl-01');
  const { isDocked, registerHeroRef, undock } = useHeroCardDocking();

  const filteredFiles = () => {
    const filter = statusFilter();
    if (filter === 'all') return mockModifiedFiles;
    return mockModifiedFiles.filter(f => f.status === filter);
  };

  return (
    <div class="flex h-full bg-gray-950" data-testid="task-details-sub-agent-tree">
      {/* Left sidebar */}
      <div class="flex w-80 flex-col border-r border-gray-800 bg-gray-900">
        {/* Sub-session tree (always open for story) */}
        <SubSessionMenu
          sessions={mockSubSessions}
          currentSessionId={currentSessionId()}
          position={{ x: 0, y: 0 }}
          isOpen={true}
          onSelect={id => setCurrentSessionId(id)}
          onClose={() => {}}
        />
        <ModifiedFiles
          files={filteredFiles()}
          searchQuery={searchQuery()}
          onSearchChange={setSearchQuery}
          statusFilter={statusFilter()}
          onStatusFilterChange={setStatusFilter}
          onFileSelect={file => {
            const idx = mockModifiedFiles.findIndex(f => f.path === file.path);
            if (idx >= 0) setSelectedFileIndex(idx);
          }}
        />
        {/* Context Files Panel - collapsed */}
        <ContextFilesPanel grouped={mockContextFilesGrouped} totalCount={7} />
        {/* Activity timeline with sub-agent events */}
        <div class="flex-1 overflow-y-auto p-4">
          <div class="flex items-center gap-2 mb-3">
            <div class="h-1.5 w-1.5 rounded-full bg-indigo-400" />
            <h3 class="text-sm font-medium text-white">Sub-Agent: {currentSessionId()}</h3>
          </div>
          <div class="space-y-0">
            <SubAgentActivityCard
              subAgentId={currentSessionId()}
              parentSessionId="sess-root"
              latestActivity="thinking: Analyzing token refresh flow requirements"
              timestamp="10:05:00"
            />
            <ThoughtCard
              thought="I need to implement token refresh with rotation. Starting with the refresh endpoint handler..."
              timestamp="10:05:15"
            />
            <SubAgentActivityCard
              subAgentId={currentSessionId()}
              parentSessionId="sess-root"
              latestActivity="file_edit: Writing src/auth/refresh.ts"
              timestamp="10:06:00"
            />
            <EditedCard
              files={[{ path: 'src/auth/refresh.ts', linesAdded: 45, linesRemoved: 0 }]}
              timestamp="10:06:30"
            />
            <SubAgentActivityCard
              subAgentId={currentSessionId()}
              parentSessionId="sess-root"
              latestActivity="tool_use: Running cargo test auth::refresh"
              timestamp="10:07:00"
            />
            <BranchInsertionPoint position={0} onBranch={pos => console.log('Branch at', pos)} />
          </div>
        </div>
        <div class="border-t border-gray-800 p-4" ref={registerHeroRef}>
          <HeroCard
            elapsedMs={90000}
            isRunning={true}
            onStop={() => {}}
            isDocked={isDocked()}
            onUndock={undock}
          >
            <RanCard command="cargo test auth::refresh" exitCode={-1} timestamp="10:07:30" />
          </HeroCard>
        </div>
      </div>

      {/* Main content */}
      <div class="flex-1 overflow-y-auto">
        <div class="sticky top-0 z-20 border-b border-gray-800 bg-gray-950 px-4 py-3">
          <div class="flex items-center justify-between">
            <div class="flex items-center gap-2">
              <h2 class="text-lg font-medium text-white">{props.session.prompt}</h2>
              <span class="text-xs font-mono text-indigo-400 bg-indigo-400/10 px-2 py-0.5 rounded">
                {currentSessionId()}
              </span>
            </div>
            <span class="text-sm text-orange-400">● running</span>
          </div>
        </div>
        <FileDiff
          file={mockModifiedFiles[selectedFileIndex()]!}
          index={selectedFileIndex()}
          totalFiles={mockModifiedFiles.length}
          onNavigate={(direction, currentIndex) => {
            if (direction === 'next' && currentIndex < mockModifiedFiles.length - 1) {
              setSelectedFileIndex(currentIndex + 1);
            } else if (direction === 'prev' && currentIndex > 0) {
              setSelectedFileIndex(currentIndex - 1);
            }
          }}
          diffContent={mockFileDiffs[mockModifiedFiles[selectedFileIndex()]!.path] ?? ''}
        />
      </div>
    </div>
  );
};

/**
 * Full orchestration task details combining all harness features.
 *
 * Demonstrates ContextFilesPanel, harness activity cards, sub-session
 * navigation, HeroCard with active orchestration, and milestone progress.
 */
const TaskDetailsFullOrchestrationContent = (props: { session: SessionCardViewProps }) => {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');
  const [selectedFileIndex, setSelectedFileIndex] = createSignal(0);
  const [currentSessionId, setCurrentSessionId] = createSignal('sess-root');
  const { isDocked, registerHeroRef, undock } = useHeroCardDocking();

  const filteredFiles = () => {
    const filter = statusFilter();
    if (filter === 'all') return mockModifiedFiles;
    return mockModifiedFiles.filter(f => f.status === filter);
  };

  return (
    <div class="flex h-full bg-gray-950" data-testid="task-details-full-orchestration">
      {/* Left sidebar */}
      <div class="flex w-80 flex-col border-r border-gray-800 bg-gray-900">
        {/* Sub-session navigation */}
        <SubSessionMenu
          sessions={mockSubSessions}
          currentSessionId={currentSessionId()}
          position={{ x: 0, y: 0 }}
          isOpen={true}
          onSelect={id => setCurrentSessionId(id)}
          onClose={() => {}}
        />
        <ModifiedFiles
          files={filteredFiles()}
          searchQuery={searchQuery()}
          onSearchChange={setSearchQuery}
          statusFilter={statusFilter()}
          onStatusFilterChange={setStatusFilter}
          onFileSelect={file => {
            const idx = mockModifiedFiles.findIndex(f => f.path === file.path);
            if (idx >= 0) setSelectedFileIndex(idx);
          }}
        />
        {/* Context Files Panel */}
        <ContextFilesPanel grouped={mockContextFilesGrouped} totalCount={7} />
        {/* Activity timeline with all harness event types */}
        <div class="flex-1 overflow-y-auto p-4">
          <div class="flex items-center gap-2 mb-3">
            <div class="h-1.5 w-1.5 rounded-full bg-brand" />
            <h3 class="text-sm font-medium text-white">Agent Activity</h3>
          </div>
          <div class="space-y-0">
            <UserCard
              content="Implement full OAuth2 authentication with PKCE, refresh token rotation, and comprehensive test coverage"
              inputType="text"
              isConfirmed={true}
              timestamp="10:20:00"
            />
            <OrchestrationActivityCard
              kind="session_created"
              description="Created root orchestration session"
              targetSessionId="sess-root"
              timestamp="10:20:05"
            />
            <OrchestrationActivityCard
              kind="specs_searched"
              description="Found 2 matching specs: auth-oauth2.spec, auth-testing.spec"
              timestamp="10:20:10"
            />
            <ThoughtCard
              thought="Breaking down the OAuth2 implementation into three parallel work streams: token refresh, PKCE flow, and test coverage..."
              timestamp="10:20:30"
            />
            <DelegationActivityCard
              kind="started"
              description="Spawning 3 sub-agents for parallel implementation"
              activeSubAgents={3}
              totalSubAgents={3}
              timestamp="10:21:00"
            />
            <SubAgentActivityCard
              subAgentId="sess-impl-01"
              parentSessionId="sess-root"
              latestActivity="thinking: Planning token refresh with rotation strategy"
              timestamp="10:21:30"
            />
            <SubAgentActivityCard
              subAgentId="sess-impl-02"
              parentSessionId="sess-root"
              latestActivity="file_edit: Implementing PKCE challenge/verifier generation"
              timestamp="10:22:00"
            />
            <EditedCard
              files={[
                { path: 'src/auth/oauth2.ts', linesAdded: 25, linesRemoved: 3 },
                { path: 'src/config.ts', linesAdded: 5, linesRemoved: 1 },
              ]}
              timestamp="10:22:30"
            />
            <DelegationActivityCard
              kind="step"
              description="Token refresh complete, 2 agents still active"
              activeSubAgents={2}
              totalSubAgents={3}
              timestamp="10:23:00"
            />
            <OrchestrationActivityCard
              kind="milestone_updated"
              description="M0 completed: Project setup and dependencies verified"
              timestamp="10:23:30"
            />
            <SubAgentActivityCard
              subAgentId="sess-test-01"
              parentSessionId="sess-impl-01"
              latestActivity="tool_use: Running cargo test --lib auth::refresh -- --nocapture"
              timestamp="10:24:00"
            />
            <ThoughtCard
              thought="M0 is done. Moving to M1: Token refresh with rotation. Tests for refresh logic are passing..."
              timestamp="10:24:30"
            />
            <EditedCard
              files={[{ path: 'tests/auth.test.ts', linesAdded: 120, linesRemoved: 0 }]}
              timestamp="10:25:00"
            />
            <OrchestrationActivityCard
              kind="review_requested"
              description="Requesting review of token rotation implementation"
              targetSessionId="sess-impl-01"
              timestamp="10:25:30"
            />
            <BranchInsertionPoint position={0} onBranch={pos => console.log('Branch at', pos)} />
          </div>
        </div>
        {/* Hero card with active orchestration */}
        <div class="border-t border-gray-800 p-4" ref={registerHeroRef}>
          <HeroCard
            elapsedMs={330000}
            isRunning={true}
            onStop={() => {}}
            isDocked={isDocked()}
            onUndock={undock}
          >
            <RanCard
              command="cargo test --all-features --no-fail-fast"
              exitCode={-1}
              timestamp="10:25:45"
            />
          </HeroCard>
        </div>
      </div>

      {/* Main content */}
      <div class="flex-1 overflow-y-auto">
        <div class="sticky top-0 z-20 border-b border-gray-800 bg-gray-950 px-4 py-3">
          <div class="flex items-center justify-between">
            <h2 class="text-lg font-medium text-white">{props.session.prompt}</h2>
            <div class="flex items-center gap-3">
              <span class="text-xs text-amber-400 bg-amber-400/10 px-2 py-0.5 rounded">
                Orchestrated
              </span>
              <span class="text-xs text-teal-400 bg-teal-400/10 px-2 py-0.5 rounded">
                2/3 agents
              </span>
              <span class="text-sm text-orange-400">● running</span>
            </div>
          </div>
          {/* Milestone progress bar */}
          <div class="mt-2">
            <MilestoneProgressBar data={mockMilestoneData} />
          </div>
        </div>
        <FileDiff
          file={mockModifiedFiles[selectedFileIndex()]!}
          index={selectedFileIndex()}
          totalFiles={mockModifiedFiles.length}
          onNavigate={(direction, currentIndex) => {
            if (direction === 'next' && currentIndex < mockModifiedFiles.length - 1) {
              setSelectedFileIndex(currentIndex + 1);
            } else if (direction === 'prev' && currentIndex > 0) {
              setSelectedFileIndex(currentIndex - 1);
            }
          }}
          diffContent={mockFileDiffs[mockModifiedFiles[selectedFileIndex()]!.path] ?? ''}
        />
      </div>
    </div>
  );
};

// =============================================================================
// Harness Feature Stories
// =============================================================================

/** Task details with ContextFilesPanel showing files grouped by reason. */
export const TaskDetailsWithContextFiles: Story = {
  render: () => {
    const session = createSessionViewProps({
      sessionId: 'session-ctx',
      prompt: 'Implement OAuth2 authentication with refresh token rotation',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2',
      canStop: true,
      canCancel: true,
    });

    return (
      <AppPageLayout>
        <TaskDetailsWithContextFilesContent session={session} />
      </AppPageLayout>
    );
  },
};

/** Task details with harness-specific activity cards (orchestration, sub-agent, delegation). */
export const TaskDetailsWithHarnessEvents: Story = {
  render: () => {
    const session = createSessionViewProps({
      sessionId: 'session-harness',
      prompt: 'Implement OAuth2 with refresh token rotation across 3 sub-agents',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2-orchestrated',
      canStop: true,
      canCancel: true,
    });

    return (
      <AppPageLayout>
        <TaskDetailsWithHarnessEventsContent session={session} />
      </AppPageLayout>
    );
  },
};

/** Task details with sub-agent session tree navigation. */
export const TaskDetailsWithSubAgentTree: Story = {
  render: () => {
    const session = createSessionViewProps({
      sessionId: 'session-tree',
      prompt: 'Token refresh implementation (sub-agent)',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2',
      canStop: true,
      canCancel: true,
    });

    return (
      <AppPageLayout>
        <TaskDetailsWithSubAgentTreeContent session={session} />
      </AppPageLayout>
    );
  },
};

/** Full orchestration view combining all harness features. */
export const TaskDetailsFullOrchestration: Story = {
  render: () => {
    const session = createSessionViewProps({
      sessionId: 'session-full-orch',
      prompt:
        'Implement full OAuth2 authentication with PKCE, refresh token rotation, and comprehensive test coverage',
      sessionStatus: 'running',
      repoName: 'agent-harbor-core',
      branch: 'feature/oauth2-full',
      canStop: true,
      canCancel: true,
    });

    return (
      <AppPageLayout>
        <TaskDetailsFullOrchestrationContent session={session} />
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
          <h1 class="text-xl font-medium text-heading">Dashboard</h1>
          <p class="mt-1 text-sm text-secondary">Overview of your Agent Harbor deployment.</p>
        </div>
        <div class="rounded-lg border border-bdr-subtle bg-surface-overlay p-8 text-center">
          <p class="text-secondary">Dashboard stats will load from the API.</p>
          <p class="text-xs text-muted mt-2">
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
          <h1 class="text-xl font-medium text-heading">Tenants</h1>
          <p class="mt-1 text-sm text-secondary">
            Manage tenant organizations and their configurations.
          </p>
        </div>
        <TenantList initialData={mockTenantListData} />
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
          <h1 class="text-xl font-medium text-heading">Audit Logs</h1>
          <p class="mt-1 text-sm text-secondary">
            Review security events, access decisions, and administrative actions.
          </p>
        </div>
        <AuditLogViewer initialData={mockAuditLogData} />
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
      <PortalDashboard initialData={mockPortalDashboardData} />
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
