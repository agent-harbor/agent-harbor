/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * MockTaskDetailsShell — a minimal, dependency-light reproduction of the
 * task-details page chrome used by the three Manager-Followup prototypes.
 *
 * The shell renders:
 * - A top bar (logo, breadcrumbs slot, search, right-side controls slot)
 * - A left sidebar with the running-tasks list (slot for header content above the list)
 * - A center "activity timeline" placeholder
 * - A bottom InstructionsCard (the existing target: the focused leaf session)
 *
 * Each prototype supplies its affordance via slot props. We deliberately do
 * NOT import AppPageLayout from Pages.stories.tsx — keeping the shell local
 * makes the prototypes easy to evaluate and discard.
 */

import { For, Show, createSignal, type JSX } from 'solid-js';
import { StorybookProviders } from '../MockProviders';
import { InstructionsCard } from '~/components/task-details/InstructionsCard';
import { mockAvailableModels } from '../fixtures/task-details';
import { ROLE_COLOR, ROLE_LABEL, demoRunningTasks, type ActiveAgent } from './fixtures';
import type { SessionRole } from '~/viewmodel/session-breadcrumbs-vm';

export interface MockTaskDetailsShellProps {
  /** Slot rendered between the workspace icon and the search box. */
  breadcrumbsSlot?: JSX.Element;
  /** Optional slot rendered to the right of the breadcrumbs, before search. */
  topBarManagerSlot?: JSX.Element;
  /** Slot inserted at the top of the left sidebar, above the task list. */
  sidebarTopSlot?: JSX.Element;
  /** The agent the bottom InstructionsCard currently targets. */
  focusedAgent: ActiveAgent;
  /** Optional label appended after "Send follow-up to …" in the placeholder. */
  focusedAgentTaglineOverride?: string;
  /** Default text in the bottom InstructionsCard, helpful for "processing" demos. */
  initialBottomText?: string;
  /** Whether the bottom card shows the STOP state. */
  isProcessing?: boolean;
}

export function MockTaskDetailsShell(props: MockTaskDetailsShellProps): JSX.Element {
  const [activeTaskId, setActiveTaskId] = createSignal('task-oauth');

  const focusedRoleLabel = () => ROLE_LABEL[props.focusedAgent.role as SessionRole];
  const focusedRoleColor = () => ROLE_COLOR[props.focusedAgent.role as SessionRole];

  return (
    <StorybookProviders>
      <div class="flex h-[760px] flex-col bg-surface-page font-mono text-primary">
        {/* ============ TOP BAR ============ */}
        <header class="relative z-30 flex items-center gap-3 border-b border-bdr-subtle bg-surface-page px-4 py-2">
          {/* Sidebar toggle (cosmetic) */}
          <button class="p-1.5 rounded text-brand cursor-pointer" title="Toggle task list">
            <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
              <line x1="9" y1="3" x2="9" y2="21" stroke-width="1.5" />
            </svg>
          </button>

          {/* Logo */}
          <div class="flex items-center gap-2 flex-shrink-0">
            <span
              class="inline-block h-5 w-5 rounded"
              style={{
                background:
                  'radial-gradient(circle at 30% 30%, var(--brand-primary), var(--brand-hover))',
              }}
              aria-hidden="true"
            />
            <span class="text-xs font-bold tracking-tight text-heading">Agent Harbor</span>
          </div>

          {/* Breadcrumbs slot */}
          <div class="flex items-center gap-1 min-w-0 flex-shrink">{props.breadcrumbsSlot}</div>

          {/* Manager input slot (Option 2) lives here */}
          <Show when={props.topBarManagerSlot}>
            <div class="flex-1 min-w-0 flex justify-center">{props.topBarManagerSlot}</div>
          </Show>
          <Show when={!props.topBarManagerSlot}>
            <div class="flex-1" />
          </Show>

          {/* Right-side controls (search + bell) */}
          <div class="flex items-center gap-2 flex-shrink-0">
            <div class="flex items-center gap-1.5 rounded-lg border border-bdr px-2 py-1">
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
                class="w-40 bg-transparent text-xs text-primary placeholder-muted outline-none"
              />
              <kbd class="rounded border border-bdr bg-surface-hover px-1 py-0.5 text-[8px] text-muted">
                ⌘K
              </kbd>
            </div>
          </div>
        </header>

        {/* ============ BODY ============ */}
        <main class="flex flex-1 min-h-0">
          {/* LEFT SIDEBAR */}
          <aside class="flex w-72 flex-shrink-0 flex-col border-r border-bdr-subtle bg-surface-overlay">
            {/* Top slot (Option 3 manager card slots here) */}
            <Show when={props.sidebarTopSlot}>
              <div class="border-b border-bdr-subtle p-2">{props.sidebarTopSlot}</div>
            </Show>

            {/* "New Task" button */}
            <Show when={!props.sidebarTopSlot}>
              <div class="p-2">
                <button class="w-full flex items-center justify-center gap-2 rounded-lg border border-brand/15 px-3 py-2 text-xs font-medium text-brand/60 hover:bg-brand/10 hover:text-brand hover:border-brand/30 transition-colors cursor-pointer">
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
            </Show>

            {/* Running tasks list */}
            <div class="flex-1 overflow-y-auto px-2 pb-2">
              <div class="px-1.5 pt-1 pb-1 text-[9px] uppercase tracking-wider text-muted">
                Running tasks
              </div>
              <For each={demoRunningTasks}>
                {task => (
                  <button
                    onClick={() => setActiveTaskId(task.id)}
                    class={`mb-1 flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors cursor-pointer ${
                      activeTaskId() === task.id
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
                                ? 'bg-status-queued'
                                : 'bg-status-success'
                      }`}
                    />
                    <span class="flex-1 truncate text-[11px]">{task.prompt}</span>
                    <Show when={task.activeAgents > 0}>
                      <span class="rounded bg-surface-hover px-1 text-[9px] text-muted">
                        {task.activeAgents}
                      </span>
                    </Show>
                  </button>
                )}
              </For>
            </div>
          </aside>

          {/* CENTER: activity timeline placeholder + bottom InstructionsCard */}
          <section class="flex min-w-0 flex-1 flex-col bg-surface-overlay">
            <div class="flex-1 overflow-y-auto p-4">
              <div class="mb-3 text-[10px] uppercase tracking-wider text-muted">Activity</div>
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
              <div class="mb-1 text-[9px] uppercase tracking-wider text-muted">
                Send to:{' '}
                <span style={{ color: focusedRoleColor() }}>
                  {focusedRoleLabel()} — {props.focusedAgent.label}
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
                isProcessing={props.isProcessing ?? false}
                initialText={props.initialBottomText ?? ''}
                placeholder={
                  props.focusedAgentTaglineOverride ?? `Send follow-up to ${focusedRoleLabel()}…`
                }
              />
            </div>
          </section>
        </main>
      </div>
    </StorybookProviders>
  );
}
