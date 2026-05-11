/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Manager-Followup — Option 1: Active-agents quick-switch in the breadcrumb tail.
 *
 * After the existing session breadcrumb, we render a row of small AgentAvatar
 * chips representing every currently-active session belonging to the task
 * (manager + impl + reviewers + supervisor…). Clicking a chip "focuses" that
 * session: the activity panel and the bottom InstructionsCard retarget to it.
 *
 * This keeps the *existing* InstructionsCard unchanged — it always points to
 * whatever the user has currently selected. The new affordance is purely a
 * navigation primitive that surfaces the Manager alongside the leaves.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { MockTaskDetailsShell } from './Shell';
import { AgentAvatar } from './AgentAvatar';
import {
  demoActiveAgents,
  DEFAULT_FOCUSED_AGENT_ID,
  ROLE_LABEL,
  type ActiveAgent,
} from './fixtures';
import type { SessionRole } from '~/viewmodel/session-breadcrumbs-vm';

// =============================================================================
// Prototype component: breadcrumb tail with active-agent avatars
// =============================================================================

interface BreadcrumbWithAgentsProps {
  agents: ActiveAgent[];
  focusedId: string;
  onFocus: (id: string) => void;
}

function ChevronSeparator(): JSX.Element {
  return (
    <svg
      class="h-3 w-3 flex-shrink-0 text-muted"
      fill="none"
      stroke="currentColor"
      viewBox="0 0 24 24"
    >
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
    </svg>
  );
}

function BreadcrumbWithAgents(props: BreadcrumbWithAgentsProps): JSX.Element {
  return (
    <nav class="flex items-center gap-1.5 text-xs" aria-label="Task breadcrumbs">
      {/* workspace */}
      <button class="rounded px-1.5 py-1 text-secondary hover:bg-surface-hover">
        agent-harbor
      </button>
      <ChevronSeparator />
      {/* task title */}
      <span class="max-w-[260px] truncate text-primary">
        Implement OAuth2 authentication with refresh tokens
      </span>
      <ChevronSeparator />
      {/* fork name */}
      <span class="text-cyan-300/70 font-medium truncate max-w-[120px]">Claude Opus 4.6</span>

      {/* progress pill */}
      <span class="ml-1 flex items-center gap-1" title="2 of 5 milestones complete">
        <div class="h-1 w-14 overflow-hidden rounded-full bg-white/[0.08]">
          <div class="h-full bg-blue-400/50" style={{ width: '40%' }} />
        </div>
        <span class="text-[9px] text-muted">2/5</span>
      </span>

      {/* === The new affordance === */}
      <div
        class="ml-2 flex items-center gap-1.5 rounded-full border border-white/[0.06] bg-surface-page/60 px-1.5 py-0.5"
        data-testid="active-agents-row"
        aria-label="Active agents for this task"
      >
        <span class="text-[8px] uppercase tracking-wider text-muted/70 pl-1">
          {props.agents.length} live
        </span>
        <For each={props.agents}>
          {agent => (
            <AgentAvatar
              agent={agent}
              size="sm"
              isSelected={agent.id === props.focusedId}
              onClick={() => props.onFocus(agent.id)}
            />
          )}
        </For>
      </div>
    </nav>
  );
}

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Prototypes/Manager Followup/Option 1 — Breadcrumb Avatars',
  parameters: {
    layout: 'fullscreen',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
    docs: {
      description: {
        component:
          'Quick-switch via avatar chips appended to the breadcrumbs. ' +
          'Clicking an avatar retargets the existing InstructionsCard (and the activity timeline) ' +
          'to that session — including the Manager. The InstructionsCard itself is unchanged.',
      },
    },
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta;

type Story = StoryObj;

// =============================================================================
// Stories — one per scenario
// =============================================================================

function renderShell(initialFocusedId: string, isProcessing = false) {
  const [focusedId, setFocusedId] = createSignal(initialFocusedId);
  const focusedAgent = () => demoActiveAgents.find(a => a.id === focusedId())!;

  return () => (
    <MockTaskDetailsShell
      breadcrumbsSlot={
        <BreadcrumbWithAgents
          agents={demoActiveAgents}
          focusedId={focusedId()}
          onFocus={id => {
            console.log('[Option 1] Focus session:', id);
            setFocusedId(id);
          }}
        />
      }
      focusedAgent={focusedAgent()}
      isProcessing={isProcessing}
    />
  );
}

/**
 * Default: a reviewer is currently focused. Clicking the purple **MG** chip
 * in the breadcrumb retargets the input to the Manager session.
 */
export const FocusedOnReviewer: Story = {
  render: renderShell(DEFAULT_FOCUSED_AGENT_ID),
};

/** User has clicked the Manager avatar — input now targets the Manager. */
export const FocusedOnManager: Story = {
  render: renderShell('mgr-1'),
};

/** Leaf session is running; STOP button is shown in the bottom card. */
export const LeafProcessing: Story = {
  render: renderShell('rev-test', true),
};

/**
 * Stress test: imagine 8 concurrent agents (a coordinator dispatching many
 * parallel reviewers). Avatars compete for breadcrumb space — useful to gauge
 * whether the row needs horizontal scrolling, an overflow chip, or a cap.
 */
export const ManyActiveAgents: Story = {
  render: () => {
    const many: ActiveAgent[] = [
      { id: 'mgr-1', role: 'manager', label: 'Manager — Mega-refactor', status: 'running' },
      { id: 'coord', role: 'coordinator', label: 'Coordinator', status: 'running' },
      { id: 'r1', role: 'reviewer', label: 'Security Review', status: 'running' },
      { id: 'r2', role: 'reviewer', label: 'Test Integrity Review', status: 'running' },
      { id: 'r3', role: 'reviewer', label: 'Goal Adherence Review', status: 'running' },
      { id: 'r4', role: 'reviewer', label: 'Style/Lint Review', status: 'running' },
      { id: 'r5', role: 'reviewer', label: 'Perf Review', status: 'running' },
      { id: 'res', role: 'research', label: 'WebAuthn Research', status: 'running' },
    ];
    const [focusedId, setFocusedId] = createSignal('mgr-1');
    const focusedAgent = () => many.find(a => a.id === focusedId())!;
    return (
      <MockTaskDetailsShell
        breadcrumbsSlot={
          <BreadcrumbWithAgents
            agents={many}
            focusedId={focusedId()}
            onFocus={id => setFocusedId(id)}
          />
        }
        focusedAgent={focusedAgent()}
      />
    );
  },
};

/**
 * Hovering an avatar reveals the role label inline. Variant kept separate so
 * the user can compare a "labels-on" layout against the compact default and
 * decide which reads better.
 */
export const WithInlineLabels: Story = {
  render: () => {
    const [focusedId, setFocusedId] = createSignal(DEFAULT_FOCUSED_AGENT_ID);
    const focusedAgent = () => demoActiveAgents.find(a => a.id === focusedId())!;
    return (
      <MockTaskDetailsShell
        breadcrumbsSlot={
          <nav class="flex items-center gap-1.5 text-xs" aria-label="Task breadcrumbs">
            <button class="rounded px-1.5 py-1 text-secondary hover:bg-surface-hover">
              agent-harbor
            </button>
            <ChevronSeparator />
            <span class="max-w-[260px] truncate text-primary">OAuth2 with refresh tokens</span>
            <ChevronSeparator />
            <span class="text-cyan-300/70 font-medium">Claude Opus 4.6</span>
            <div class="ml-2 flex items-center gap-1 rounded-full border border-white/[0.06] bg-surface-page/60 px-1.5 py-0.5">
              <For each={demoActiveAgents}>
                {agent => {
                  const isSel = () => agent.id === focusedId();
                  return (
                    <button
                      onClick={() => setFocusedId(agent.id)}
                      class={`flex items-center gap-1.5 rounded-full pl-0.5 pr-2 py-0.5 text-[10px] transition-colors cursor-pointer ${
                        isSel()
                          ? 'bg-cyan-500/15 text-cyan-200'
                          : 'text-secondary hover:bg-surface-hover/40'
                      }`}
                    >
                      <AgentAvatar agent={agent} size="sm" isSelected={isSel()} />
                      <Show when={isSel()}>
                        <span class="font-medium">{ROLE_LABEL[agent.role as SessionRole]}</span>
                      </Show>
                    </button>
                  );
                }}
              </For>
            </div>
          </nav>
        }
        focusedAgent={focusedAgent()}
      />
    );
  },
};
