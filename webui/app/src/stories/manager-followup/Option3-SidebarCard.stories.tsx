/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Manager-Followup — Option 3: Manager InstructionsCard in the left sidebar.
 *
 * The left sidebar (which lists running tasks) gets a Manager-branded
 * InstructionsCard pinned to its top. The semantics widen accordingly: the
 * Manager is workspace-scoped (per Manager-Agent.md §Multi-Project Awareness),
 * so this affordance can be used both to nudge the Manager about the current
 * task AND to ask it to spin up a fresh task — which is why placing it next
 * to the running-tasks list reads as natural.
 *
 * Trade-off versus Option 2: more vertical real estate (the sidebar is
 * usually open anyway) but it disappears when the user collapses the sidebar
 * for diff-focused work.
 */

import { Show, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { MockTaskDetailsShell } from './Shell';
import { AgentAvatar } from './AgentAvatar';
import { InstructionsCard } from '~/components/task-details/InstructionsCard';
import { mockAvailableModels } from '../fixtures/task-details';
import { demoActiveAgents, DEFAULT_FOCUSED_AGENT_ID } from './fixtures';

// =============================================================================
// Prototype component
// =============================================================================

interface SidebarManagerCardProps {
  initialText?: string;
  isProcessing?: boolean;
  /** When true, the card shows a compact "tell manager something" hint
   *  instead of the full card — to demonstrate a space-saving variant. */
  compact?: boolean;
}

function SidebarManagerCard(props: SidebarManagerCardProps): JSX.Element {
  const managerAgent = demoActiveAgents.find(a => a.role === 'manager')!;

  return (
    <div
      class="rounded-lg border border-purple-400/25 bg-purple-400/[0.04]"
      data-testid="sidebar-manager-card"
      style={{
        'background-image':
          'linear-gradient(135deg, rgba(192,132,252,0.08), rgba(192,132,252,0) 60%)',
      }}
    >
      <div class="flex items-center gap-2 border-b border-purple-400/15 px-2 py-1.5">
        <AgentAvatar agent={managerAgent} size="sm" hideStatus />
        <span class="text-[10px] font-bold uppercase tracking-wider text-purple-200/80">
          Manager
        </span>
        <span class="ml-auto text-[9px] text-muted/80">workspace-scoped</span>
      </div>

      <Show
        when={!props.compact}
        fallback={
          <button class="flex w-full items-center gap-2 px-2 py-2 text-left text-[11px] text-secondary hover:bg-purple-400/10 transition-colors cursor-pointer">
            <svg
              class="h-3.5 w-3.5 text-purple-300"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M12 4v16m8-8H4"
              />
            </svg>
            Tell the Manager what to do next…
          </button>
        }
      >
        <div class="p-1.5">
          <InstructionsCard
            onSubmit={text => console.log('[Option 3] Submit to Manager:', text)}
            onStop={() => console.log('[Option 3] Stop Manager')}
            showModelSelector={true}
            availableModels={mockAvailableModels}
            selectedModels={[{ model: 'Claude Opus 4.6', count: 1 }]}
            onModelsChange={s => console.log('Manager models:', s)}
            contextUsagePercent={28}
            initialText={props.initialText ?? ''}
            isProcessing={props.isProcessing ?? false}
            placeholder={'Message the Manager. It can re-prioritise this task or start a new one.'}
          />
        </div>
      </Show>
    </div>
  );
}

/** Plain breadcrumb reused across stories. */
function PlainBreadcrumb(): JSX.Element {
  return (
    <nav class="flex items-center gap-1.5 text-xs">
      <button class="rounded px-1.5 py-1 text-secondary hover:bg-surface-hover">
        agent-harbor
      </button>
      <svg class="h-3 w-3 text-muted" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
      </svg>
      <span class="max-w-[260px] truncate text-primary">
        Implement OAuth2 authentication with refresh tokens
      </span>
      <svg class="h-3 w-3 text-muted" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
      </svg>
      <span class="text-cyan-300/70 font-medium">Claude Opus 4.6</span>
    </nav>
  );
}

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Prototypes/Manager Followup/Option 3 — Sidebar Manager Card',
  parameters: {
    layout: 'fullscreen',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
    docs: {
      description: {
        component:
          'Pins a Manager-branded InstructionsCard to the top of the running-tasks ' +
          'sidebar. Convenient when the user thinks in terms of "ask the Manager to do/start X" ' +
          'rather than "follow up on the current task". Disappears when the sidebar is collapsed.',
      },
    },
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta;

type Story = StoryObj;

const focusedAgent = () => demoActiveAgents.find(a => a.id === DEFAULT_FOCUSED_AGENT_ID)!;

// =============================================================================
// Stories
// =============================================================================

/** Default: full Manager InstructionsCard sits above the running-tasks list. */
export const Idle: Story = {
  render: () => (
    <MockTaskDetailsShell
      breadcrumbsSlot={<PlainBreadcrumb />}
      sidebarTopSlot={<SidebarManagerCard />}
      focusedAgent={focusedAgent()}
    />
  ),
};

/** Mid-drafting: pre-filled instructions illustrate how the card grows. */
export const WithDraft: Story = {
  render: () => (
    <MockTaskDetailsShell
      breadcrumbsSlot={<PlainBreadcrumb />}
      sidebarTopSlot={
        <SidebarManagerCard
          initialText={
            'Once OAuth2 finishes M2, kick off a parallel task to add per-endpoint rate limits — ' +
            'reuse the token-bucket strategy from the API gateway.'
          }
        />
      }
      focusedAgent={focusedAgent()}
    />
  ),
};

/** Compact variant: a single-line trigger that opens the full card on click. */
export const CompactPlaceholder: Story = {
  render: () => (
    <MockTaskDetailsShell
      breadcrumbsSlot={<PlainBreadcrumb />}
      sidebarTopSlot={<SidebarManagerCard compact />}
      focusedAgent={focusedAgent()}
    />
  ),
};

/** Manager is currently mid-heartbeat — STOP button visible. */
export const ManagerProcessing: Story = {
  render: () => (
    <MockTaskDetailsShell
      breadcrumbsSlot={<PlainBreadcrumb />}
      sidebarTopSlot={
        <SidebarManagerCard
          isProcessing
          initialText="Re-evaluate the security review findings against M2 acceptance criteria."
        />
      }
      focusedAgent={focusedAgent()}
    />
  ),
};
