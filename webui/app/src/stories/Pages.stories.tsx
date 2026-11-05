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
import { For, Show, createSignal } from 'solid-js';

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
import { InstructionsCard } from '../components/task-details/InstructionsCard';
import { SessionBreadcrumbs } from '../components/task-details/SessionBreadcrumbs';
import { TaskListItem } from '../components/task-details/TaskListItem';

// Admin/portal components
import { TenantList } from '../components/admin/TenantList';
import { AuditLogViewer } from '../components/admin/AuditLogViewer';
import { PortalDashboard } from '../components/portal/PortalDashboard';
import { PortalDocs } from '../components/portal/PortalDocs';
import type { TenantListResponse, AuditLogResponse } from '../services/admin/types';
import type { PortalDashboardSummary } from '../services/portal/types';
import { SupportTicketForm } from '../components/portal/SupportTicketForm';
import { AccountMenu } from '../components/layout/AccountMenu';
import { DashboardContent } from '../components/layout/DashboardContent';
import type { FilterOption } from '../components/layout/FilterBar';
import type { AccountMenuData } from '../viewmodel/account-menu-vm';
import { InputRequiredIndicator } from '../components/common/InputRequiredIndicator';
import { TaskCard } from '../components/task-feed/session/TaskCard';
import { mockTaskList, mockAvailableModels } from './fixtures/task-details';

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
                onActivate={() => console.log('Open the top inbox item')}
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
      onNewDraft={() => console.log('New draft')}
    />
  );
};

// =============================================================================
// Event-to-card rendering
// =============================================================================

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
