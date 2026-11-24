/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Manager-Followup — Finalized design.
 *
 * Combines the favoured pieces of Options 1 and 2:
 * - A live-agents row at the tail of the breadcrumbs (Option 1).
 * - A dedicated **chevron-down** beside the Manager avatar that opens the
 *   Option-2 popup (full InstructionsCard for the Manager).
 *
 * Other refinements requested:
 * - `Ctrl+M` ("Message manager") global shortcut: opens the popup and
 *   focuses the textarea. Advertised in the footer.
 * - Truly elastic task title in the breadcrumb: the title is the only
 *   `flex-1 min-w-0 truncate` item in the row, so it's the first thing to
 *   shrink when the top bar gets crowded. Everything else (workspace, fork
 *   name, progress, agents row, manager chevron, search) is `flex-shrink-0`.
 *
 * This file is intentionally self-contained — it doesn't depend on Shell.tsx
 * because the layout semantics are different (elastic title, footer, lifted
 * popup state for the keyboard shortcut). Drop the other Option-* files when
 * you're ready to commit to this direction.
 */

import { createEffect, createSignal, For, onCleanup, onMount, Show, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { StorybookProviders } from '../MockProviders';
import { InstructionsCard } from '~/components/task-details/InstructionsCard';
import { mockAvailableModels } from '../fixtures/task-details';
import { AgentAvatar } from './AgentAvatar';
import {
  demoActiveAgents,
  demoRunningTasks,
  DEFAULT_FOCUSED_AGENT_ID,
  ROLE_COLOR,
  ROLE_LABEL,
  type ActiveAgent,
} from './fixtures';
import type { SessionRole } from '~/viewmodel/session-breadcrumbs-vm';

// =============================================================================
// Manager chevron group: avatar + chevron + popup
// =============================================================================

interface ManagerChevronGroupProps {
  manager: ActiveAgent;
  isOpen: boolean;
  onToggle: () => void;
  onClose: () => void;
  /** Hand the textarea back so the parent can focus it on Ctrl+M. */
  registerTextarea: (el: HTMLTextAreaElement) => void;
}

function ManagerChevronGroup(props: ManagerChevronGroupProps): JSX.Element {
  let popoverRef: HTMLDivElement | undefined;

  // Close on outside click while open
  onMount(() => {
    const onDocMouseDown = (e: MouseEvent) => {
      if (!props.isOpen) return;
      if (!popoverRef) return;
      if (!popoverRef.contains(e.target as Node)) {
        props.onClose();
      }
    };
    document.addEventListener('mousedown', onDocMouseDown);
    onCleanup(() => document.removeEventListener('mousedown', onDocMouseDown));
  });

  return (
    <div class="relative flex-shrink-0" data-testid="manager-chevron-group">
      {/* Avatar + chevron presented as a single rounded chip */}
      <div
        class={`
          flex items-center gap-0.5 rounded-full pl-0.5 pr-0.5 py-0.5
          transition-colors
          ${
            props.isOpen
              ? 'bg-brand-primary/15 border border-brand-primary/60'
              : 'bg-surface-hover border border-bdr-interactive hover:bg-brand-primary/10'
          }
        `}
      >
        <AgentAvatar agent={props.manager} size="sm" />
        <button
          type="button"
          onClick={() => props.onToggle()}
          class="flex h-5 w-5 cursor-pointer items-center justify-center rounded-full text-secondary hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-primary"
          aria-label="Message Manager"
          aria-expanded={props.isOpen}
          aria-haspopup="dialog"
          title="Message Manager (Ctrl+M)"
          data-testid="manager-chevron-button"
        >
          <svg
            class={`h-3 w-3 transition-transform ${props.isOpen ? 'rotate-180' : ''}`}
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
      </div>

      {/* Popup */}
      <Show when={props.isOpen}>
        <div
          ref={popoverRef}
          class="popup-surface absolute right-0 top-full z-50 mt-1 w-[640px] max-w-[calc(100vw-1rem)]"
          data-testid="manager-popover"
          role="dialog"
          aria-label="Message Manager"
        >
          <div
            class="flex items-center gap-2 border-b border-bdr-subtle px-3 py-1.5 text-[13px] font-semibold text-heading"
            style={{
              background:
                'linear-gradient(90deg, color-mix(in oklab, var(--manager-accent) 8%, transparent), transparent 60%)',
            }}
          >
            <AgentAvatar agent={props.manager} size="sm" hideStatus />
            <span>Manager — {props.manager.label}</span>
            <span class="ml-auto text-muted">
              ⇧ Appends to <code class="text-brand">.ah/instructions.md</code>
            </span>
            <button
              type="button"
              onClick={() => props.onClose()}
              class="ml-1 rounded p-0.5 text-muted hover:bg-surface-hover hover:text-primary cursor-pointer"
              aria-label="Close manager popup"
              title="Close (Esc)"
            >
              <svg class="h-3 w-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M6 18L18 6M6 6l12 12"
                />
              </svg>
            </button>
          </div>
          <div class="p-2">
            <InstructionsCard
              onSubmit={text => {
                console.log('[Final] Submit to Manager:', text);
                props.onClose();
              }}
              onStop={() => console.log('[Final] Stop Manager')}
              showModelSelector={true}
              availableModels={mockAvailableModels}
              selectedModels={[{ model: 'Claude Opus 4.6', count: 1 }]}
              onModelsChange={s => console.log('Manager models:', s)}
              contextUsagePercent={28}
              placeholder="Message the Manager. Supports @file and /workflow autocomplete, drag-drop attachments, model override."
              registerPromptTextarea={el => props.registerTextarea(el)}
            />
          </div>
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Elastic breadcrumb: title is the only flex-1, everything else flex-shrink-0
// =============================================================================

interface ElasticBreadcrumbProps {
  agents: ActiveAgent[];
  isManagerPopupOpen: boolean;
  onToggleManager: () => void;
  onCloseManager: () => void;
  onFocusAgent: (id: string) => void;
  focusedAgentId: string;
  registerManagerTextarea: (el: HTMLTextAreaElement) => void;
}

function Chevron(): JSX.Element {
  return (
    <svg
      class="h-3 w-3 flex-shrink-0 text-muted"
      fill="none"
      stroke="currentColor"
      viewBox="0 0 24 24"
      aria-hidden="true"
    >
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
    </svg>
  );
}

function ElasticBreadcrumb(props: ElasticBreadcrumbProps): JSX.Element {
  const manager = () => props.agents.find(a => a.role === 'manager')!;
  const leaves = () => props.agents.filter(a => a.role !== 'manager');

  return (
    <nav class="flex min-w-0 flex-1 items-center gap-1.5 text-xs" aria-label="Task breadcrumbs">
      {/* Workspace — fixed */}
      <button class="flex-shrink-0 rounded px-1.5 py-1 text-secondary hover:bg-surface-hover">
        agent-harbor
      </button>
      <Chevron />

      {/* Task title — the ELASTIC element. Shrinks first under pressure. */}
      <span
        class="min-w-0 flex-1 truncate text-primary"
        title="Implement OAuth2 authentication with refresh tokens"
      >
        Implement OAuth2 authentication with refresh tokens
      </span>
      <Chevron />

      {/* Fork name — fixed */}
      <span class="flex-shrink-0 max-w-[140px] truncate font-medium text-brand/70">
        Claude Opus 4.6
      </span>

      {/* Progress pill — fixed */}
      <button
        class="flex flex-shrink-0 items-center gap-1 cursor-pointer group"
        title="2 of 5 milestones — click to view"
      >
        <div class="h-1 w-14 overflow-hidden rounded-full bg-bdr-interactive/40 group-hover:bg-bdr-interactive/60 transition-colors">
          <div class="h-full bg-status-active/50" style={{ width: '40%' }} />
        </div>
        <span class="text-[11px] text-muted">2/5</span>
      </button>

      {/* Live-agents row — fixed */}
      <div
        class="ml-1 flex flex-shrink-0 items-center gap-1.5 rounded-full border border-bdr-subtle bg-surface-page/60 px-1.5 py-0.5"
        data-testid="active-agents-row"
        aria-label={`${props.agents.length} active agents`}
      >
        <span class="pl-0.5 text-[11px] uppercase tracking-wider text-muted/70">
          {props.agents.length} live
        </span>
        <For each={leaves()}>
          {agent => (
            <AgentAvatar
              agent={agent}
              size="sm"
              isSelected={agent.id === props.focusedAgentId}
              onClick={() => props.onFocusAgent(agent.id)}
            />
          )}
        </For>
        {/* Manager: avatar + chevron, opens popup */}
        <ManagerChevronGroup
          manager={manager()}
          isOpen={props.isManagerPopupOpen}
          onToggle={props.onToggleManager}
          onClose={props.onCloseManager}
          registerTextarea={props.registerManagerTextarea}
        />
      </div>
    </nav>
  );
}

// =============================================================================
// Final shell — top bar (with elastic breadcrumb), sidebar, center, footer.
// Footer advertises Ctrl+M.
// =============================================================================

interface FinalShellProps {
  /** Force the Manager popup open from the story (for screenshot stories). */
  forceManagerOpen?: boolean;
  /** Pre-fill the focused-leaf input. */
  focusedDraft?: string;
  /** Set the focused-leaf "processing" state. */
  isLeafProcessing?: boolean;
  /** Override the active-agents list (used by NarrowViewport / ManyAgents). */
  agents?: ActiveAgent[];
  /** Initially focused agent id. */
  initialFocusedId?: string;
  /** Banner shown after the user opens via Ctrl+M, for the keyboard story. */
  showShortcutBanner?: boolean;
}

function FinalShell(props: FinalShellProps): JSX.Element {
  const agents = () => props.agents ?? demoActiveAgents;
  const [focusedId, setFocusedId] = createSignal(
    props.initialFocusedId ?? DEFAULT_FOCUSED_AGENT_ID,
  );
  const [isManagerOpen, setIsManagerOpen] = createSignal(props.forceManagerOpen ?? false);
  const [openedViaShortcut, setOpenedViaShortcut] = createSignal(false);

  // Textarea ref handed back by InstructionsCard via registerPromptTextarea.
  let managerTextarea: HTMLTextAreaElement | undefined;
  const registerManagerTextarea = (el: HTMLTextAreaElement) => {
    managerTextarea = el;
  };

  // When the popup opens, focus the textarea on the next tick. This is the
  // same hook used by the Ctrl+M shortcut and by the chevron click.
  createEffect(() => {
    if (isManagerOpen()) {
      queueMicrotask(() => managerTextarea?.focus());
    }
  });

  // Global Ctrl+M ("Message manager") and Esc-to-close.
  onMount(() => {
    if (typeof window === 'undefined') return;
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && (e.key === 'm' || e.key === 'M')) {
        e.preventDefault();
        setIsManagerOpen(true);
        setOpenedViaShortcut(true);
        // Hide the "opened via shortcut" banner after a moment so it doesn't
        // linger. The popup stays open until the user dismisses it.
        setTimeout(() => setOpenedViaShortcut(false), 2500);
        return;
      }
      if (e.key === 'Escape' && isManagerOpen()) {
        e.preventDefault();
        setIsManagerOpen(false);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    onCleanup(() => window.removeEventListener('keydown', onKeyDown));
  });

  const focusedAgent = () => agents().find(a => a.id === focusedId()) ?? agents()[0]!;
  const focusedRoleLabel = () => ROLE_LABEL[focusedAgent().role as SessionRole];
  const focusedRoleColor = () => ROLE_COLOR[focusedAgent().role as SessionRole];

  return (
    <StorybookProviders>
      <div class="app-frame flex h-screen min-h-[760px] flex-col bg-surface-page text-primary">
        {/* ============ TOP BAR ============ */}
        {/* In the macOS app the row sits on the lights' axis (y = 32): the bar is the
            shared top bar's: a 10 px top edge, a 44 px row and its rule (TOP-57). */}
        <header class="window-titlebar relative z-30 flex items-center gap-3 border-b border-bdr-subtle bg-surface-section px-4 py-2 window-inset:h-[calc(var(--window-titlebar-height)+1px)] window-inset:pt-2.5 window-inset:pb-0 window-inset:pl-[var(--window-controls-inset-start)]">
          {/* Sidebar toggle — fixed */}
          <button
            class="flex-shrink-0 rounded p-1.5 text-brand cursor-pointer"
            title="Toggle task list"
          >
            <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="9" y1="3" x2="9" y2="21" stroke-width="1.5" />
            </svg>
          </button>

          {/* Logo — fixed */}
          <div class="flex flex-shrink-0 items-center gap-2">
            <span
              class="inline-block h-5 w-5 rounded"
              style={{
                background:
                  'radial-gradient(circle at 30% 30%, var(--brand-primary), var(--brand-hover))',
              }}
              aria-hidden="true"
            />
            <span class="hidden text-xs font-bold tracking-tight text-heading sm:inline">
              Agent Harbor
            </span>
          </div>

          {/* Elastic breadcrumb (title shrinks first) */}
          <ElasticBreadcrumb
            agents={agents()}
            isManagerPopupOpen={isManagerOpen()}
            onToggleManager={() => setIsManagerOpen(v => !v)}
            onCloseManager={() => setIsManagerOpen(false)}
            onFocusAgent={id => setFocusedId(id)}
            focusedAgentId={focusedId()}
            registerManagerTextarea={registerManagerTextarea}
          />

          {/* Right controls — fixed */}
          <div class="flex flex-shrink-0 items-center gap-2">
            <div class="flex items-center gap-1.5 rounded-lg border border-bdr-subtle px-2 py-1">
              <svg
                class="h-3.5 w-3.5 text-muted"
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
                placeholder="Search…"
                class="w-32 bg-transparent text-xs text-primary placeholder-muted outline-none"
              />
              <kbd class="rounded border border-bdr-interactive bg-surface-hover px-1 py-0.5 text-[11px] text-muted">
                ⌘K
              </kbd>
            </div>
          </div>
        </header>

        {/* "Opened via Ctrl+M" toast — only visible briefly after the shortcut */}
        <Show when={openedViaShortcut() || props.showShortcutBanner}>
          <div
            class="border-b border-bdr-subtle bg-surface-section px-4 py-1 text-center text-xs text-secondary"
            data-testid="shortcut-banner"
          >
            <kbd class="rounded border border-bdr-interactive bg-surface-hover px-1 py-0.5 text-[11px] text-heading">
              Ctrl + M
            </kbd>{' '}
            Manager popup opened — textarea focused
          </div>
        </Show>

        {/* ============ BODY ============ */}
        <main class="flex flex-1 min-h-0">
          {/* LEFT SIDEBAR */}
          <aside class="flex w-72 flex-shrink-0 flex-col border-r border-bdr-subtle bg-surface-overlay">
            <div class="p-2">
              <button class="flex w-full cursor-pointer items-center justify-center gap-2 rounded-lg border border-brand/15 px-3 py-2 text-xs font-medium text-brand/60 transition-colors hover:border-brand/30 hover:bg-brand/10 hover:text-brand">
                <svg class="h-3.5 w-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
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
            <div class="flex-1 overflow-y-auto px-2 pb-2">
              <div class="px-1.5 pb-1 pt-1 text-[11px] uppercase tracking-wider text-muted">
                Running tasks
              </div>
              <For each={demoRunningTasks}>
                {task => (
                  <button
                    class={`mb-1 flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors cursor-pointer ${
                      task.id === 'task-oauth'
                        ? 'bg-brand-primary/10 text-brand'
                        : 'text-secondary hover:bg-surface-hover/40'
                    }`}
                  >
                    <span
                      class={`h-1.5 w-1.5 flex-shrink-0 rounded-full ${
                        task.status === 'running'
                          ? 'bg-status-active animate-pulse'
                          : task.status === 'paused'
                            ? 'bg-status-paused'
                            : task.status === 'failed'
                              ? 'bg-status-error'
                              : task.status === 'queued'
                                ? 'bg-bdr-interactive'
                                : 'bg-status-success'
                      }`}
                    />
                    <span class="flex-1 truncate text-[11px]">{task.prompt}</span>
                    <Show when={task.activeAgents > 0}>
                      <span class="rounded bg-surface-hover px-1 text-[11px] text-muted">
                        {task.activeAgents}
                      </span>
                    </Show>
                  </button>
                )}
              </For>
            </div>
          </aside>

          {/* CENTER: activity + leaf InstructionsCard */}
          <section class="flex min-w-0 flex-1 flex-col bg-surface-overlay">
            <div class="flex-1 overflow-y-auto p-4">
              <div class="mb-3 text-[11px] uppercase tracking-wider text-muted">Activity</div>
              <div class="space-y-3 text-[11px] text-secondary">
                <div class="rounded border border-bdr-subtle bg-surface-page/40 p-3">
                  <span class="text-brand/80">YOU WROTE</span>
                  <p class="mt-1 text-primary">
                    Implement OAuth2 authentication with refresh token rotation.
                  </p>
                </div>
                <div class="rounded border border-bdr-subtle bg-surface-page/40 p-3">
                  <span style={{ color: focusedRoleColor() }}>{focusedRoleLabel()}</span>
                  <p class="mt-1">
                    Scanning <code class="text-brand">src/auth/oauth2.ts</code> for token lifetime
                    handling…
                  </p>
                </div>
                <div class="rounded border border-bdr-subtle bg-surface-page/40 p-3">
                  <span style={{ color: focusedRoleColor() }}>{focusedRoleLabel()}</span>
                  <p class="mt-1">
                    Found 3 refresh-token paths. Verifying replay-attack protection on
                    <code class="text-brand"> POST /auth/refresh</code>.
                  </p>
                </div>
              </div>
            </div>

            <div class="border-t border-bdr-subtle p-3">
              <div class="mb-1 text-[11px] uppercase tracking-wider text-muted">
                Send to:{' '}
                <span style={{ color: focusedRoleColor() }}>
                  {focusedRoleLabel()} — {focusedAgent().label}
                </span>
              </div>
              <InstructionsCard
                onSubmit={text => console.log('Submit to leaf:', text)}
                onStop={() => console.log('Stop leaf')}
                showModelSelector={true}
                availableModels={mockAvailableModels}
                selectedModels={[{ model: 'Claude Opus 4.6', count: 1 }]}
                onModelsChange={s => console.log('Models:', s)}
                contextUsagePercent={42}
                isProcessing={props.isLeafProcessing ?? false}
                initialText={props.focusedDraft ?? ''}
                placeholder={`Send follow-up to ${focusedRoleLabel()}…`}
              />
            </div>
          </section>
        </main>

        {/* ============ FOOTER ============ */}
        <footer class="flex items-center justify-between border-t border-bdr-subtle bg-surface-page px-4 py-1.5 text-[11px] text-muted/70">
          <span class="flex items-center gap-3">
            <span>
              <kbd class="rounded border border-bdr-interactive bg-surface-hover px-1 py-0.5 text-[11px]">
                ↑↓
              </kbd>{' '}
              Navigate
            </span>
            <span>
              <kbd class="rounded border border-bdr-interactive bg-surface-hover px-1 py-0.5 text-[11px]">
                Enter
              </kbd>{' '}
              Expand
            </span>
            <span>
              <kbd class="rounded border border-bdr-interactive bg-surface-hover px-1 py-0.5 text-[11px]">
                Ctrl+F
              </kbd>{' '}
              Search
            </span>
            {/* The new one */}
            <span class="text-secondary">
              <kbd class="rounded border border-bdr-interactive bg-surface-hover px-1 py-0.5 text-[11px] text-heading">
                Ctrl+M
              </kbd>{' '}
              Message manager
            </span>
          </span>
          <span class="text-muted/60">agent-harbor • session-detail</span>
        </footer>
      </div>
    </StorybookProviders>
  );
}

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Prototypes/Manager Followup/Final — Chevron + Popup + Ctrl+M',
  parameters: {
    layout: 'fullscreen',
    docs: {
      description: {
        component:
          'Picked design: live-agents row in the breadcrumb (Option 1) + a ' +
          'chevron-down beside the Manager avatar that opens the Option-2 popup. ' +
          'Ctrl+M opens & focuses the popup, advertised in the footer. The task ' +
          'title is the elastic element so it shrinks first when the bar gets tight.',
      },
    },
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta;

type Story = StoryObj;

// =============================================================================
// Stories
// =============================================================================

/** Default state: collapsed popup, leaf selected, 4 live agents. */
export const Default: Story = {
  render: () => <FinalShell />,
};

/** Popup opened by clicking the chevron next to the Manager avatar. */
export const ManagerPopupOpen: Story = {
  render: () => <FinalShell forceManagerOpen />,
};

/**
 * Popup opened by pressing Ctrl+M — a transient banner confirms the shortcut
 * fired and the textarea got focused. Press Esc to close.
 */
export const OpenedViaCtrlM: Story = {
  render: () => <FinalShell forceManagerOpen showShortcutBanner />,
};

/** A reviewer is the focused leaf, manager popup is closed. */
export const FocusedOnReviewer: Story = {
  render: () => <FinalShell initialFocusedId="rev-sec" />,
};

/** Leaf is processing — STOP button shown in the bottom card. */
export const LeafProcessing: Story = {
  render: () => <FinalShell initialFocusedId="rev-test" isLeafProcessing />,
};

/**
 * Stress test: 8 concurrent agents (coordinator + many parallel reviewers +
 * a research session). The breadcrumb title should visibly shrink to keep
 * the live-agents row, manager chevron, and search box in frame.
 */
export const ManyAgentsNarrow: Story = {
  render: () => (
    <FinalShell
      agents={[
        { id: 'mgr-1', role: 'manager', label: 'Manager — Mega-refactor', status: 'running' },
        { id: 'coord', role: 'coordinator', label: 'Coordinator', status: 'running' },
        { id: 'r1', role: 'reviewer', label: 'Security Review', status: 'running' },
        { id: 'r2', role: 'reviewer', label: 'Test Integrity Review', status: 'running' },
        { id: 'r3', role: 'reviewer', label: 'Goal Adherence Review', status: 'running' },
        { id: 'r4', role: 'reviewer', label: 'Style/Lint Review', status: 'running' },
        { id: 'r5', role: 'reviewer', label: 'Perf Review', status: 'running' },
        { id: 'res', role: 'research', label: 'WebAuthn Research', status: 'running' },
      ]}
      initialFocusedId="r1"
    />
  ),
  parameters: {
    viewport: { defaultViewport: 'tablet' },
    docs: {
      description: {
        story:
          'Title shrinks while everything else holds. Try resizing the Storybook canvas to see the breakpoint.',
      },
    },
  },
};
