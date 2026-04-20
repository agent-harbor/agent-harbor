/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Arena Chat/Research page.
 *
 * Each story renders a specific visual state of the arena UI.
 * Uses the StorybookProviders wrapper for context.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { createSignal, Show } from 'solid-js';
import { StorybookProviders } from '../../stories/MockProviders';
import type {
  ArenaCategory,
  ArenaBattleResult,
  ThinkingLevel,
  ArenaMode,
} from '@agent-harbor/rest-client';
import {
  getCategoryLabel,
  getArenaModeLabel,
  getThinkingLevelLabel,
  getResultLabel,
} from '../../viewmodel/arena-vm';

// =============================================================================
// Shared Arena View Component (simplified for stories)
// =============================================================================

interface ArenaStoryProps {
  category: ArenaCategory;
  thinkingLevel: ThinkingLevel;
  mode: ArenaMode;
  prompt: string;
  phase: 'idle' | 'streaming' | 'voting' | 'revealed';
  responseA?: string;
  responseB?: string;
  result?: ArenaBattleResult;
  revealedModelA?: string;
  revealedModelB?: string;
  eloChangeA?: number;
  eloChangeB?: number;
}

function ArenaStoryView(props: ArenaStoryProps) {
  return (
    <StorybookProviders>
      <div class="flex h-[700px] flex-col bg-surface">
        {/* Header */}
        <div class="border-b border-default px-6">
          <h1 class="py-4 text-xl font-semibold text-primary">Arena</h1>
          <nav class="flex gap-0">
            {(['chat', 'research', 'deep-thinking'] as ArenaCategory[]).map(cat => (
              <button
                class={`px-4 py-3 text-sm font-medium border-b-2 transition-colors ${
                  props.category === cat
                    ? 'border-brand text-brand'
                    : 'border-transparent text-secondary'
                }`}
              >
                {getCategoryLabel(cat)}
              </button>
            ))}
          </nav>
        </div>

        {/* Content */}
        <div class="flex-1 overflow-y-auto p-6">
          <div class="mx-auto max-w-4xl space-y-4">
            {/* Prompt */}
            <textarea
              value={props.prompt}
              class="w-full rounded-lg border border-default bg-surface p-4 text-primary placeholder:text-muted"
              rows={3}
              readOnly
              placeholder="Enter your question..."
            />

            {/* Controls */}
            <div class="flex flex-wrap items-center gap-4">
              <div class="flex rounded-lg border border-default">
                {(['instant', 'think', 'xthink', 'deep-think'] as ThinkingLevel[]).map(level => (
                  <span
                    class={`px-3 py-1.5 text-xs font-medium ${
                      props.thinkingLevel === level
                        ? 'bg-brand text-on-brand rounded-lg'
                        : 'text-secondary'
                    }`}
                  >
                    {getThinkingLevelLabel(level)}
                  </span>
                ))}
              </div>
              <span class="rounded-lg border border-default px-3 py-1.5 text-xs font-medium text-primary">
                Arena: {getArenaModeLabel(props.mode)}
              </span>
              <button
                class="ml-auto rounded-lg bg-brand px-6 py-2 text-sm font-semibold text-on-brand disabled:opacity-50"
                disabled={props.phase !== 'idle'}
              >
                Battle!
              </button>
            </div>

            {/* Response panes */}
            <Show when={props.phase !== 'idle'}>
              <div class="grid grid-cols-2 gap-4 mt-6">
                {/* Model A */}
                <div class="rounded-lg border border-default bg-surface p-4">
                  <div class="mb-3 flex items-center gap-2">
                    <span class="text-sm font-semibold text-primary">Model A</span>
                    <Show when={props.phase === 'revealed' && props.revealedModelA}>
                      <span class="rounded bg-surface-elevated px-2 py-0.5 text-xs text-secondary">
                        {props.revealedModelA}
                      </span>
                      <span
                        class={`text-xs font-medium ${(props.eloChangeA ?? 0) > 0 ? 'text-status-success' : (props.eloChangeA ?? 0) < 0 ? 'text-status-error' : 'text-muted'}`}
                      >
                        {(props.eloChangeA ?? 0) > 0 ? '+' : ''}
                        {props.eloChangeA}
                      </span>
                    </Show>
                  </div>
                  <Show
                    when={props.responseA}
                    fallback={
                      <div class="space-y-2">
                        <div class="h-4 w-3/4 animate-pulse rounded bg-surface-elevated" />
                        <div class="h-4 w-full animate-pulse rounded bg-surface-elevated" />
                        <div class="h-4 w-2/3 animate-pulse rounded bg-surface-elevated" />
                      </div>
                    }
                  >
                    <div class="text-sm text-secondary whitespace-pre-wrap">{props.responseA}</div>
                  </Show>
                </div>

                {/* Model B */}
                <div class="rounded-lg border border-default bg-surface p-4">
                  <div class="mb-3 flex items-center gap-2">
                    <span class="text-sm font-semibold text-primary">Model B</span>
                    <Show when={props.phase === 'revealed' && props.revealedModelB}>
                      <span class="rounded bg-surface-elevated px-2 py-0.5 text-xs text-secondary">
                        {props.revealedModelB}
                      </span>
                      <span
                        class={`text-xs font-medium ${(props.eloChangeB ?? 0) > 0 ? 'text-status-success' : (props.eloChangeB ?? 0) < 0 ? 'text-status-error' : 'text-muted'}`}
                      >
                        {(props.eloChangeB ?? 0) > 0 ? '+' : ''}
                        {props.eloChangeB}
                      </span>
                    </Show>
                  </div>
                  <Show
                    when={props.responseB}
                    fallback={
                      <div class="space-y-2">
                        <div class="h-4 w-full animate-pulse rounded bg-surface-elevated" />
                        <div class="h-4 w-3/4 animate-pulse rounded bg-surface-elevated" />
                        <div class="h-4 w-5/6 animate-pulse rounded bg-surface-elevated" />
                      </div>
                    }
                  >
                    <div class="text-sm text-secondary whitespace-pre-wrap">{props.responseB}</div>
                  </Show>
                </div>
              </div>

              {/* Vote row */}
              <Show when={props.phase === 'voting'}>
                <div class="mt-4 flex items-center justify-center gap-3">
                  <button class="rounded-lg bg-brand px-4 py-2 text-sm font-medium text-on-brand">
                    A is better
                  </button>
                  <button class="rounded-lg bg-brand px-4 py-2 text-sm font-medium text-on-brand">
                    B is better
                  </button>
                  <button class="rounded-lg border border-default bg-surface-elevated px-4 py-2 text-sm font-medium text-primary">
                    Tie
                  </button>
                  <button class="rounded-lg border border-default bg-surface-elevated px-4 py-2 text-sm font-medium text-secondary">
                    Both bad
                  </button>
                </div>
              </Show>

              {/* After vote */}
              <Show when={props.phase === 'revealed' && props.result}>
                <div class="mt-4 flex items-center justify-center gap-4">
                  <span class="text-sm font-medium text-primary">
                    Result: {getResultLabel(props.result!)}
                  </span>
                  <button class="rounded-lg border border-default bg-surface px-4 py-2 text-sm font-medium text-primary">
                    New Battle
                  </button>
                </div>
              </Show>
            </Show>
          </div>
        </div>
      </div>
    </StorybookProviders>
  );
}

// =============================================================================
// Stories
// =============================================================================

const meta = {
  title: 'Pages/Arena',
  component: ArenaStoryView,
} satisfies Meta<typeof ArenaStoryView>;

export default meta;
type Story = StoryObj<typeof meta>;

export const EmptyState: Story = {
  args: {
    category: 'chat',
    thinkingLevel: 'instant',
    mode: 'balanced',
    prompt: '',
    phase: 'idle',
  },
};

export const BattleInProgress: Story = {
  args: {
    category: 'chat',
    thinkingLevel: 'think',
    mode: 'balanced',
    prompt: 'Explain the difference between TCP and UDP, and when you would choose each one.',
    phase: 'streaming',
  },
};

export const BattleComplete: Story = {
  args: {
    category: 'chat',
    thinkingLevel: 'think',
    mode: 'balanced',
    prompt: 'Explain the difference between TCP and UDP, and when you would choose each one.',
    phase: 'voting',
    responseA:
      'TCP (Transmission Control Protocol) is a connection-oriented protocol that ensures reliable, ordered delivery of data. It establishes a connection via a three-way handshake before transmitting data and includes mechanisms for error detection, retransmission, and flow control.\n\nUDP (User Datagram Protocol) is connectionless and provides no guarantees about delivery order or reliability. It sends datagrams without establishing a connection first.\n\nChoose TCP when you need reliability: web browsing (HTTP/HTTPS), email (SMTP), file transfers (FTP). Choose UDP when speed matters more than reliability: video streaming, online gaming, DNS queries, VoIP.',
    responseB:
      'TCP and UDP are both transport layer protocols but serve different purposes:\n\n**TCP** provides reliable, ordered data delivery with congestion control. Think of it like registered mail — you get confirmation of delivery. The tradeoff is higher latency due to connection setup and acknowledgment overhead.\n\n**UDP** is a fire-and-forget protocol. It is faster because it skips connection establishment and does not wait for acknowledgments. However, packets can arrive out of order, be duplicated, or get lost entirely.\n\n**When to use TCP:** Any application requiring data integrity — web pages, APIs, database connections, file downloads.\n\n**When to use UDP:** Real-time applications where a dropped packet is better than a delayed one — live video, gaming, IoT sensor data.',
  },
};

export const AfterVote: Story = {
  args: {
    category: 'chat',
    thinkingLevel: 'think',
    mode: 'balanced',
    prompt: 'Explain the difference between TCP and UDP, and when you would choose each one.',
    phase: 'revealed',
    responseA:
      'TCP (Transmission Control Protocol) is a connection-oriented protocol that ensures reliable, ordered delivery of data...',
    responseB: 'TCP and UDP are both transport layer protocols but serve different purposes...',
    result: 'model_b',
    revealedModelA: 'GPT-5.2',
    revealedModelB: 'Claude Opus 4.6',
    eloChangeA: -12,
    eloChangeB: 12,
  },
};

export const DeepThinkingMode: Story = {
  args: {
    category: 'deep-thinking',
    thinkingLevel: 'deep-think',
    mode: 'high-effort',
    prompt:
      'Prove that there are infinitely many primes of the form 4k+3. Provide a rigorous proof and discuss the limitations of the approach.',
    phase: 'voting',
    responseA:
      'Proof by contradiction. Suppose there are finitely many primes of the form 4k+3, say p1, p2, ..., pn. Consider N = 4 * p1 * p2 * ... * pn - 1. Note that N is of the form 4k+3...',
    responseB:
      "We prove this using a variation of Euclid's argument. Assume for contradiction that the set S = {p1, ..., pn} contains all primes congruent to 3 (mod 4). Construct M = 4 * (product of all pi) - 1...",
  },
};
