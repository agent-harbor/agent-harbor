/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Arena Chat/Research Page
 *
 * Send the same question to two anonymized LLM models and compare their
 * responses side-by-side. After both models respond, vote for a winner
 * to update ELO ratings. Models are revealed only after voting.
 */

import { createSignal, For, Show } from 'solid-js';
import { Title, Meta } from '@solidjs/meta';
import type {
  ArenaCategory,
  ArenaMode,
  ArenaBattleResult,
  ThinkingLevel,
} from '@agent-harbor/rest-client';
import {
  getCategoryLabel,
  getArenaModeLabel,
  getThinkingLevelLabel,
  getThinkingLevelDescription,
  getResultLabel,
} from '../../viewmodel/arena-vm';

// =============================================================================
// Types
// =============================================================================

type BattlePhase = 'idle' | 'streaming' | 'voting' | 'revealed';

interface BattleState {
  phase: BattlePhase;
  prompt: string;
  responseA: string;
  responseB: string;
  result?: ArenaBattleResult;
  revealedModelA?: string;
  revealedModelB?: string;
  eloChangeA?: number;
  eloChangeB?: number;
}

// =============================================================================
// Constants
// =============================================================================

const CATEGORIES: ArenaCategory[] = ['chat', 'research', 'deep-thinking'];

const ARENA_MODES: ArenaMode[] = ['high-effort', 'balanced', 'low-cost', 'random'];

const THINKING_LEVELS: ThinkingLevel[] = ['instant', 'think', 'xthink', 'deep-think'];

const VOTE_OPTIONS: { result: ArenaBattleResult; label: string; style: string }[] = [
  { result: 'model_a', label: 'A is better', style: 'bg-brand text-on-brand' },
  { result: 'model_b', label: 'B is better', style: 'bg-brand text-on-brand' },
  { result: 'tie', label: 'Tie', style: 'bg-surface-elevated text-primary border border-default' },
  {
    result: 'both_bad',
    label: 'Both bad',
    style: 'bg-surface-elevated text-secondary border border-default',
  },
];

// =============================================================================
// Component
// =============================================================================

export default function ArenaPage() {
  const [category, setCategory] = createSignal<ArenaCategory>('chat');
  const [mode, setMode] = createSignal<ArenaMode>('balanced');
  const [thinkingLevel, setThinkingLevel] = createSignal<ThinkingLevel>('instant');
  const [prompt, setPrompt] = createSignal('');
  const [battle, setBattle] = createSignal<BattleState>({
    phase: 'idle',
    prompt: '',
    responseA: '',
    responseB: '',
  });

  const canSubmit = () => prompt().trim().length > 0 && battle().phase === 'idle';

  const handleBattle = () => {
    if (!canSubmit()) return;
    setBattle({
      phase: 'streaming',
      prompt: prompt(),
      responseA: '',
      responseB: '',
    });
    // In a real implementation, this would call the API and stream responses
  };

  const handleVote = (result: ArenaBattleResult) => {
    setBattle(prev => ({
      ...prev,
      phase: 'revealed',
      result,
      // In a real implementation, these would come from the API response
      revealedModelA: 'Model A (revealed)',
      revealedModelB: 'Model B (revealed)',
      eloChangeA: result === 'model_a' ? 16 : result === 'model_b' ? -16 : 0,
      eloChangeB: result === 'model_b' ? 16 : result === 'model_a' ? -16 : 0,
    }));
  };

  const handleNewBattle = () => {
    setPrompt('');
    setBattle({ phase: 'idle', prompt: '', responseA: '', responseB: '' });
  };

  return (
    <>
      <Title>Agent Harbor — Arena</Title>
      <Meta
        name="description"
        content="Compare LLM responses head-to-head in blind arena battles"
      />

      <div class="flex h-full flex-col">
        {/* Header with category tabs */}
        <div class="border-b border-default px-6">
          <div class="flex items-center justify-between">
            <h1 class="py-4 text-xl font-semibold text-primary">Arena</h1>
          </div>
          <nav class="flex gap-0" aria-label="Arena category tabs">
            <For each={CATEGORIES}>
              {cat => (
                <button
                  onClick={() => setCategory(cat)}
                  class={`px-4 py-3 text-sm font-medium border-b-2 transition-colors ${
                    category() === cat
                      ? 'border-brand text-brand'
                      : 'border-transparent text-secondary hover:text-primary hover:border-muted'
                  }`}
                  aria-selected={category() === cat}
                  role="tab"
                >
                  {getCategoryLabel(cat)}
                </button>
              )}
            </For>
          </nav>
        </div>

        {/* Main content */}
        <div class="flex-1 overflow-y-auto p-6">
          {/* Input area */}
          <div class="mx-auto max-w-4xl space-y-4">
            {/* Prompt textarea */}
            <textarea
              value={prompt()}
              onInput={e => setPrompt(e.currentTarget.value)}
              placeholder={
                category() === 'research'
                  ? 'Enter your research brief...'
                  : 'Enter your question...'
              }
              class="w-full rounded-lg border border-default bg-surface p-4 text-primary placeholder:text-muted focus:border-brand focus:outline-none focus:ring-1 focus:ring-brand"
              rows={4}
              disabled={battle().phase !== 'idle'}
            />

            {/* Controls row */}
            <div class="flex flex-wrap items-center gap-4">
              {/* Thinking level pills */}
              <div
                class="flex rounded-lg border border-default"
                role="radiogroup"
                aria-label="Thinking level"
              >
                <For each={THINKING_LEVELS}>
                  {level => (
                    <button
                      onClick={() => setThinkingLevel(level)}
                      class={`px-3 py-1.5 text-xs font-medium transition-colors first:rounded-l-lg last:rounded-r-lg ${
                        thinkingLevel() === level
                          ? 'bg-brand text-on-brand'
                          : 'bg-surface text-secondary hover:text-primary'
                      }`}
                      role="radio"
                      aria-checked={thinkingLevel() === level}
                      title={getThinkingLevelDescription(level)}
                    >
                      {getThinkingLevelLabel(level)}
                    </button>
                  )}
                </For>
              </div>

              {/* Arena mode selector */}
              <div class="relative">
                <select
                  value={mode()}
                  onChange={e => setMode(e.currentTarget.value as ArenaMode)}
                  class="appearance-none cursor-pointer rounded-lg border border-default bg-surface px-3 py-1.5 pr-8 text-xs font-medium text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                  aria-label="Arena mode"
                >
                  <For each={ARENA_MODES}>
                    {m => <option value={m}>Arena: {getArenaModeLabel(m)}</option>}
                  </For>
                </select>
                <svg
                  class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                  aria-hidden="true"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M19 9l-7 7-7-7"
                  />
                </svg>
              </div>

              {/* Battle button */}
              <button
                onClick={handleBattle}
                disabled={!canSubmit()}
                class="ml-auto rounded-lg bg-brand px-6 py-2 text-sm font-semibold text-on-brand transition-colors hover:bg-brand-hover disabled:opacity-50 disabled:cursor-not-allowed"
              >
                Battle!
              </button>
            </div>

            {/* Response panes */}
            <Show when={battle().phase !== 'idle'}>
              <div class="grid grid-cols-2 gap-4 mt-6">
                {/* Model A pane */}
                <div class="rounded-lg border border-default bg-surface p-4">
                  <div class="mb-3 flex items-center gap-2">
                    <span class="text-sm font-semibold text-primary">Model A</span>
                    <Show when={battle().phase === 'revealed' && battle().revealedModelA}>
                      <span class="rounded bg-surface-elevated px-2 py-0.5 text-xs text-secondary">
                        {battle().revealedModelA}
                      </span>
                      <Show when={battle().eloChangeA !== undefined}>
                        <span
                          class={`text-xs font-medium ${
                            (battle().eloChangeA ?? 0) > 0
                              ? 'text-status-success'
                              : (battle().eloChangeA ?? 0) < 0
                                ? 'text-status-error'
                                : 'text-muted'
                          }`}
                        >
                          {(battle().eloChangeA ?? 0) > 0 ? '+' : ''}
                          {battle().eloChangeA}
                        </span>
                      </Show>
                    </Show>
                  </div>
                  <Show
                    when={battle().responseA}
                    fallback={
                      <div class="space-y-2">
                        <div class="h-4 w-3/4 animate-pulse rounded bg-surface-elevated" />
                        <div class="h-4 w-full animate-pulse rounded bg-surface-elevated" />
                        <div class="h-4 w-2/3 animate-pulse rounded bg-surface-elevated" />
                      </div>
                    }
                  >
                    <div class="prose prose-sm text-secondary">{battle().responseA}</div>
                  </Show>
                </div>

                {/* Model B pane */}
                <div class="rounded-lg border border-default bg-surface p-4">
                  <div class="mb-3 flex items-center gap-2">
                    <span class="text-sm font-semibold text-primary">Model B</span>
                    <Show when={battle().phase === 'revealed' && battle().revealedModelB}>
                      <span class="rounded bg-surface-elevated px-2 py-0.5 text-xs text-secondary">
                        {battle().revealedModelB}
                      </span>
                      <Show when={battle().eloChangeB !== undefined}>
                        <span
                          class={`text-xs font-medium ${
                            (battle().eloChangeB ?? 0) > 0
                              ? 'text-status-success'
                              : (battle().eloChangeB ?? 0) < 0
                                ? 'text-status-error'
                                : 'text-muted'
                          }`}
                        >
                          {(battle().eloChangeB ?? 0) > 0 ? '+' : ''}
                          {battle().eloChangeB}
                        </span>
                      </Show>
                    </Show>
                  </div>
                  <Show
                    when={battle().responseB}
                    fallback={
                      <div class="space-y-2">
                        <div class="h-4 w-full animate-pulse rounded bg-surface-elevated" />
                        <div class="h-4 w-3/4 animate-pulse rounded bg-surface-elevated" />
                        <div class="h-4 w-5/6 animate-pulse rounded bg-surface-elevated" />
                      </div>
                    }
                  >
                    <div class="prose prose-sm text-secondary">{battle().responseB}</div>
                  </Show>
                </div>
              </div>

              {/* Vote row */}
              <Show when={battle().phase === 'voting' || battle().phase === 'streaming'}>
                <div class="mt-4 flex items-center justify-center gap-3">
                  <For each={VOTE_OPTIONS}>
                    {option => (
                      <button
                        onClick={() => handleVote(option.result)}
                        disabled={battle().phase === 'streaming'}
                        class={`rounded-lg px-4 py-2 text-sm font-medium transition-colors disabled:opacity-50 disabled:cursor-not-allowed ${option.style}`}
                      >
                        {option.label}
                      </button>
                    )}
                  </For>
                </div>
              </Show>

              {/* After vote: result + new battle */}
              <Show when={battle().phase === 'revealed'}>
                <div class="mt-4 flex items-center justify-center gap-4">
                  <span class="text-sm font-medium text-primary">
                    Result: {battle().result ? getResultLabel(battle().result!) : ''}
                  </span>
                  <button
                    onClick={handleNewBattle}
                    class="rounded-lg border border-default bg-surface px-4 py-2 text-sm font-medium text-primary transition-colors hover:bg-surface-elevated"
                  >
                    New Battle
                  </button>
                </div>
              </Show>
            </Show>
          </div>
        </div>
      </div>
    </>
  );
}
