/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Manager-Followup — Option 2: Always-visible manager instructions in the top bar.
 *
 * A compact pill sits in the top bar, branded with the Manager avatar. While
 * collapsed it shows a single-line input. On focus or click it expands
 * downward into a full InstructionsCard (with autocomplete-ready textarea,
 * attachments, model selector, context indicator) anchored to the top bar.
 *
 * Distinct from Option 1: this never moves the focused leaf — it routes
 * straight to the Manager regardless of what's running.
 */

import { createSignal, Show, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { MockTaskDetailsShell } from './Shell';
import { AgentAvatar } from './AgentAvatar';
import { InstructionsCard } from '~/components/task-details/InstructionsCard';
import { mockAvailableModels } from '../fixtures/task-details';
import { demoActiveAgents, DEFAULT_FOCUSED_AGENT_ID } from './fixtures';

// =============================================================================
// Prototype components
// =============================================================================

/** Breadcrumb the top-bar version reuses (same as the existing layout). */
function PlainBreadcrumb(): JSX.Element {
  return (
    <nav class="flex items-center gap-1.5 text-xs" aria-label="Task breadcrumbs">
      <button class="rounded px-1.5 py-1 text-secondary hover:bg-surface-hover">
        agent-harbor
      </button>
      <svg class="h-3 w-3 text-muted" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
      </svg>
      <span class="max-w-[220px] truncate text-primary">
        Implement OAuth2 authentication with refresh tokens
      </span>
      <svg class="h-3 w-3 text-muted" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
      </svg>
      <span class="text-cyan-300/70 font-medium">Claude Opus 4.6</span>
    </nav>
  );
}

interface TopBarManagerInputProps {
  /** Force the popover open from the story for screenshots. */
  forceExpanded?: boolean;
  /** Pre-fill the manager input. */
  initialText?: string;
  /** Show the processing/STOP state. */
  isProcessing?: boolean;
}

function TopBarManagerInput(props: TopBarManagerInputProps): JSX.Element {
  const [isExpanded, setIsExpanded] = createSignal(props.forceExpanded ?? false);
  const [quickText, setQuickText] = createSignal(props.initialText ?? '');
  const managerAgent = demoActiveAgents.find(a => a.role === 'manager')!;

  let containerRef: HTMLDivElement | undefined;

  // Close when clicking outside
  const handleDocumentClick = (e: MouseEvent) => {
    if (!containerRef) return;
    if (!containerRef.contains(e.target as Node)) {
      setIsExpanded(false);
    }
  };

  return (
    <div
      ref={containerRef}
      class="relative"
      data-testid="topbar-manager-input"
      onFocusIn={() => {
        setIsExpanded(true);
        document.addEventListener('mousedown', handleDocumentClick);
      }}
    >
      {/* Collapsed pill */}
      <div
        class={`flex items-center gap-2 rounded-full border bg-surface-page/70 transition-all ${
          isExpanded()
            ? 'border-purple-400/40 ring-1 ring-purple-400/20'
            : 'border-white/[0.06] hover:border-white/[0.12]'
        }`}
        style={{ width: '420px' }}
      >
        <span class="pl-1">
          <AgentAvatar agent={managerAgent} size="sm" hideStatus />
        </span>
        <input
          type="text"
          value={quickText()}
          onInput={e => setQuickText(e.currentTarget.value)}
          onFocus={() => setIsExpanded(true)}
          placeholder="Tell the Manager what to do next…"
          class="flex-1 bg-transparent py-1.5 text-xs text-primary placeholder-muted outline-none"
          aria-label="Send a message to the Manager agent"
        />
        <span class="text-[9px] text-muted/80 pr-2 hidden sm:inline">
          {props.isProcessing ? 'manager busy' : 'manager idle'}
        </span>
        <button
          onClick={() => setIsExpanded(v => !v)}
          class="mr-1 rounded-full p-1 text-muted hover:bg-surface-hover hover:text-primary transition-colors cursor-pointer"
          aria-label={isExpanded() ? 'Collapse manager input' : 'Expand manager input'}
          title={isExpanded() ? 'Collapse' : 'Expand for attachments, autocomplete, models'}
        >
          <svg class="h-3.5 w-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <Show
              when={isExpanded()}
              fallback={
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M19 9l-7 7-7-7"
                />
              }
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M5 15l7-7 7 7"
              />
            </Show>
          </svg>
        </button>
      </div>

      {/* Expanded popover: full InstructionsCard floats below the top bar */}
      <Show when={isExpanded()}>
        <div
          class="absolute right-0 top-full z-40 mt-2 w-[640px] rounded-lg border border-purple-400/30 bg-surface-page shadow-lg shadow-black/40"
          data-testid="topbar-manager-popover"
        >
          <div
            class="flex items-center gap-2 border-b border-white/[0.04] px-3 py-1.5 text-[10px] uppercase tracking-wider text-muted"
            style={{
              background: 'linear-gradient(90deg, rgba(192,132,252,0.06), transparent 60%)',
            }}
          >
            <AgentAvatar agent={managerAgent} size="sm" hideStatus />
            <span class="text-purple-200/80">Manager — OAuth2 task</span>
            <span class="ml-auto text-muted">
              ⇧ Reads <code class="text-cyan-300">.ah/instructions.md</code> next iteration
            </span>
          </div>
          <div class="p-2">
            <InstructionsCard
              onSubmit={text => console.log('[Option 2] Submit to Manager:', text)}
              onStop={() => console.log('[Option 2] Stop Manager')}
              showModelSelector={true}
              availableModels={mockAvailableModels}
              selectedModels={[{ model: 'Claude Opus 4.6', count: 1 }]}
              onModelsChange={s => console.log('Manager models:', s)}
              contextUsagePercent={28}
              initialText={quickText()}
              isProcessing={props.isProcessing ?? false}
              placeholder="Send instructions to the Manager. Supports @file and /workflow autocomplete, drag-drop attachments, model override."
            />
          </div>
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Prototypes/Manager Followup/Option 2 — Top-bar Manager Input',
  parameters: {
    layout: 'fullscreen',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
    docs: {
      description: {
        component:
          'A compact, always-visible input pill in the top bar dedicated to the Manager. ' +
          'Expands on focus into a full InstructionsCard with attachments, autocomplete and ' +
          'model selector. The bottom InstructionsCard remains the leaf-agent channel.',
      },
    },
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta;

type Story = StoryObj;

// =============================================================================
// Stories
// =============================================================================

const focusedAgent = () => demoActiveAgents.find(a => a.id === DEFAULT_FOCUSED_AGENT_ID)!;

/** Default collapsed: pill sits in the top bar between breadcrumbs and search. */
export const Collapsed: Story = {
  render: () => (
    <MockTaskDetailsShell
      breadcrumbsSlot={<PlainBreadcrumb />}
      topBarManagerSlot={<TopBarManagerInput />}
      focusedAgent={focusedAgent()}
    />
  ),
};

/** User clicked or focused — full InstructionsCard pops down. */
export const ExpandedPopover: Story = {
  render: () => (
    <MockTaskDetailsShell
      breadcrumbsSlot={<PlainBreadcrumb />}
      topBarManagerSlot={<TopBarManagerInput forceExpanded />}
      focusedAgent={focusedAgent()}
    />
  ),
};

/** Pre-filled draft inside the expanded popover. */
export const ExpandedWithDraft: Story = {
  render: () => (
    <MockTaskDetailsShell
      breadcrumbsSlot={<PlainBreadcrumb />}
      topBarManagerSlot={
        <TopBarManagerInput
          forceExpanded
          initialText={
            'Pause the security reviewer — its findings are out of scope for M2. ' +
            'Re-prioritise the rate-limiting work next.'
          }
        />
      }
      focusedAgent={focusedAgent()}
    />
  ),
};

/** Manager is busy (heartbeat firing) — the pill shows "manager busy" + STOP. */
export const ManagerProcessing: Story = {
  render: () => (
    <MockTaskDetailsShell
      breadcrumbsSlot={<PlainBreadcrumb />}
      topBarManagerSlot={
        <TopBarManagerInput
          forceExpanded
          isProcessing
          initialText="Continue from where you left off."
        />
      }
      focusedAgent={focusedAgent()}
    />
  ),
};
