/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Arena page View: send the same question to two anonymized models,
 * compare their answers side by side, vote, then see the models revealed with
 * their ELO change. A pure View: the route owns the state; the story renders
 * this same View (ARENA §8: no story-only copy of the page).
 */

import { For, Show, createEffect, on, type JSX } from 'solid-js';
import type {
  ArenaBattleResult,
  ArenaCategory,
  ArenaMode,
  ThinkingLevel,
} from '@agent-harbor/rest-client';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import {
  getArenaModeLabel,
  getCategoryLabel,
  getResultLabel,
  getThinkingLevelDescription,
  getThinkingLevelLabel,
} from '@agent-harbor/webui-shared/viewmodel/arena-vm';

import type { ArenaSideEnd } from './services';

/**
 * `ended`: a side did not complete (failed, timed out) or the battle was
 * cancelled; there is no vote (ArenaMode.md § When an answer does not complete).
 */
export type BattlePhase = 'idle' | 'streaming' | 'voting' | 'revealed' | 'ended';

export interface BattleState {
  phase: BattlePhase;
  prompt: string;
  responseA: string;
  responseB: string;
  result?: ArenaBattleResult;
  revealedModelA?: string;
  revealedModelB?: string;
  eloChangeA?: number;
  eloChangeB?: number;
  /** How side A ended when it did not complete (`ended` only). */
  endA?: ArenaSideEnd;
  /** How side B ended when it did not complete (`ended` only). */
  endB?: ArenaSideEnd;
}

export interface ArenaPageViewProps {
  category: ArenaCategory;
  mode: ArenaMode;
  thinkingLevel: ThinkingLevel;
  prompt: string;
  battle: BattleState;
  onCategoryChange: (category: ArenaCategory) => void;
  onModeChange: (mode: ArenaMode) => void;
  onThinkingLevelChange: (level: ThinkingLevel) => void;
  onPromptInput: (prompt: string) => void;
  onBattle: () => void;
  onVote: (result: ArenaBattleResult) => void;
  /** Ends a running battle with no vote. */
  onCancel: () => void;
  /** Asks again with the same prompt, after a failure or a time-out. */
  onRetry: () => void;
  onNewBattle: () => void;
}

export const ARENA_CATEGORIES: ArenaCategory[] = ['chat', 'research', 'deep-thinking'];
const ARENA_MODES: ArenaMode[] = ['high-effort', 'balanced', 'low-cost', 'random'];
const THINKING_LEVELS: ThinkingLevel[] = ['instant', 'think', 'xthink', 'deep-think'];

/** The four votes share one secondary style; none looks chosen before the vote (WUI-HF-10). */
const VOTE_OPTIONS: { result: ArenaBattleResult; label: string }[] = [
  { result: 'model_a', label: 'A is better' },
  { result: 'model_b', label: 'B is better' },
  { result: 'tie', label: 'Tie' },
  { result: 'both_bad', label: 'Both bad' },
];

/** An ELO change: an arrow and the number in a status text tone, never colour alone. */
function EloDelta(props: { value: number }): JSX.Element {
  return (
    <span
      class={`text-xs font-semibold tabular-nums ${
        props.value > 0
          ? 'text-status-success-text'
          : props.value < 0
            ? 'text-status-error-text'
            : 'text-secondary'
      }`}
    >
      {props.value > 0 ? `▲ +${props.value}` : props.value < 0 ? `▼ −${-props.value}` : '±0'}
    </span>
  );
}

function AnswerPane(props: {
  label: string;
  response: string;
  revealedModel?: string | undefined;
  eloChange?: number | undefined;
  revealed: boolean;
  winner: boolean;
  /** The battle waits for this side's answer. */
  writing: boolean;
  /** The side did not complete: its reason in place of its answer (ARENA-7). */
  end?: ArenaSideEnd | undefined;
}): JSX.Element {
  return (
    <section
      class={`rounded-lg border p-4 ${
        props.winner ? 'border-status-success bg-surface-elevated' : SESSION_CARD_SURFACE
      }`}
      aria-label={props.label}
    >
      <div class="mb-3 flex items-center gap-2">
        <h2 class="text-sm font-semibold text-heading">{props.label}</h2>
        <Show when={props.revealed && props.revealedModel}>
          <span class="rounded bg-surface-hover px-2 py-0.5 text-xs font-medium text-primary">
            {props.revealedModel}
          </span>
          <Show when={props.eloChange !== undefined}>
            <EloDelta value={props.eloChange ?? 0} />
          </Show>
        </Show>
        <Show when={props.writing}>
          <span class="ml-auto text-xs text-secondary" role="status">
            Writing…
          </span>
        </Show>
      </div>
      <Show when={props.end}>
        {end => (
          <p
            class="text-sm text-status-error-text"
            data-testid="arena-side-end"
            data-end={end().end}
          >
            {end().reason}
          </p>
        )}
      </Show>
      <Show when={props.writing}>
        <div class="space-y-2" aria-hidden="true" data-skeleton="">
          <div class="h-4 w-3/4 animate-pulse rounded bg-surface-skeleton" />
          <div class="h-4 w-full animate-pulse rounded bg-surface-skeleton" />
          <div class="h-4 w-2/3 animate-pulse rounded bg-surface-skeleton" />
        </div>
      </Show>
      <Show when={!props.end && props.response}>
        <Markdown source={props.response} class="text-sm leading-relaxed text-primary" />
      </Show>
    </section>
  );
}

export function ArenaPageView(props: ArenaPageViewProps): JSX.Element {
  const canSubmit = () => props.prompt.trim().length > 0 && props.battle.phase === 'idle';
  const revealed = () => props.battle.phase === 'revealed';
  const ended = () => props.battle.phase === 'ended';
  const cancelled = () =>
    props.battle.endA?.end === 'cancelled' || props.battle.endB?.end === 'cancelled';
  const writing = (response: string) => props.battle.phase === 'streaming' && !response;
  // What the page's status region announces when a battle ends with no vote.
  const endedStatus = () => {
    if (!ended()) return '';
    const sides = [
      props.battle.endA ? `Model A: ${props.battle.endA.reason}` : '',
      props.battle.endB ? `Model B: ${props.battle.endB.reason}` : '',
    ].filter(Boolean);
    return [cancelled() ? 'Battle cancelled. No vote.' : 'This battle ended. No vote.', ...sides]
      .join(' ')
      .trim();
  };
  // The vote row's buttons leave with it: the focus moves to what replaced
  // them (the ended row's first action, or Cancel battle after a retry), so a
  // keyboard user is not dropped to the page.
  let endedRow: HTMLDivElement | undefined;
  let cancelButton: HTMLButtonElement | undefined;
  createEffect(
    on(
      () => props.battle.phase,
      (phase, was) => {
        if (phase === was || typeof document === 'undefined') return;
        queueMicrotask(() => {
          const active = document.activeElement;
          if (active && active !== document.body && active.isConnected) return;
          if (phase === 'ended') endedRow?.querySelector<HTMLElement>('button')?.focus();
          else if (phase === 'streaming' && was === 'ended') cancelButton?.focus();
        });
      },
      { defer: true },
    ),
  );
  return (
    <div class="flex h-full min-h-0 flex-col bg-surface-page">
      {/* Header with category tabs */}
      <div class="border-b border-bdr px-gutter-page">
        <h2 class="pt-4 pb-2 text-xs font-semibold uppercase tracking-wide text-secondary">
          Arena
        </h2>
        <nav class="flex gap-1" aria-label="Arena category tabs" role="tablist">
          <For each={ARENA_CATEGORIES}>
            {cat => (
              <button
                onClick={() => props.onCategoryChange(cat)}
                class="tab"
                aria-selected={props.category === cat}
                role="tab"
              >
                {getCategoryLabel(cat)}
              </button>
            )}
          </For>
        </nav>
      </div>

      {/* Main content */}
      <div class="flex-1 overflow-y-auto p-gutter-page">
        <div class="max-w-6xl space-y-4">
          <textarea
            value={props.prompt}
            onInput={e => props.onPromptInput(e.currentTarget.value)}
            placeholder={
              props.category === 'research' ? 'Enter your research brief…' : 'Enter your question…'
            }
            aria-label={props.category === 'research' ? 'Research brief' : 'Question'}
            class="input w-full p-4 text-sm"
            rows={4}
            // Read-only while a battle runs: the asked prompt stays the same
            // input (fill, edge, text) as the page's other fields.
            readOnly={props.battle.phase !== 'idle'}
          />

          {/* Controls row: one 32 px height */}
          <div class="flex flex-wrap items-center gap-3">
            <div class="segmented h-8" role="radiogroup" aria-label="Thinking level">
              <For each={THINKING_LEVELS}>
                {level => (
                  <button
                    onClick={() => props.onThinkingLevelChange(level)}
                    class="segmented-item"
                    role="radio"
                    aria-checked={props.thinkingLevel === level}
                    title={getThinkingLevelDescription(level)}
                  >
                    {getThinkingLevelLabel(level)}
                  </button>
                )}
              </For>
            </div>

            <label class="flex items-center gap-2 text-xs font-medium text-secondary">
              Arena mode
              <select
                value={props.mode}
                onChange={e => props.onModeChange(e.currentTarget.value as ArenaMode)}
              >
                <For each={ARENA_MODES}>
                  {m => <option value={m}>{getArenaModeLabel(m)}</option>}
                </For>
              </select>
            </label>

            {/* The one primary of an idle arena: the brand fill once there is a
                prompt. While a battle runs it is the neutral disabled primary,
                and it says why; the round's own action (the votes, then New
                battle) is the active one. */}
            <button
              onClick={() => props.onBattle()}
              disabled={!canSubmit()}
              title={
                props.battle.phase === 'idle'
                  ? undefined
                  : revealed() || ended()
                    ? 'Start a new battle below'
                    : props.battle.phase === 'streaming'
                      ? 'Wait for both answers, or cancel the battle'
                      : 'Vote on this battle first'
              }
              class="btn btn-primary ml-auto px-6"
            >
              Battle!
            </button>
          </div>

          <Show when={props.battle.phase === 'idle'}>
            <p class="text-xs text-secondary">
              Two anonymous models answer the same prompt. Vote for the better answer to reveal
              which models they were.
            </p>
          </Show>

          {/* Always mounted, so a battle's end is announced when its text arrives. */}
          <p class="sr-only" role="status" data-testid="arena-status">
            {endedStatus()}
          </p>

          {/* Response panes */}
          <Show when={props.battle.phase !== 'idle'}>
            <div class="mt-6 grid grid-cols-1 gap-4 md:grid-cols-2">
              <AnswerPane
                label="Model A"
                response={props.battle.responseA}
                revealedModel={props.battle.revealedModelA}
                eloChange={props.battle.eloChangeA}
                revealed={revealed()}
                winner={revealed() && props.battle.result === 'model_a'}
                writing={writing(props.battle.responseA)}
                end={props.battle.endA}
              />
              <AnswerPane
                label="Model B"
                response={props.battle.responseB}
                revealedModel={props.battle.revealedModelB}
                eloChange={props.battle.eloChangeB}
                revealed={revealed()}
                winner={revealed() && props.battle.result === 'model_b'}
                writing={writing(props.battle.responseB)}
                end={props.battle.endB}
              />
            </div>

            <Show when={props.battle.phase === 'voting' || props.battle.phase === 'streaming'}>
              <div class="mt-4 flex items-center justify-center gap-3">
                <For each={VOTE_OPTIONS}>
                  {option => (
                    <button
                      onClick={() => props.onVote(option.result)}
                      disabled={props.battle.phase === 'streaming'}
                      title={
                        props.battle.phase === 'streaming' ? 'Waiting for both answers' : undefined
                      }
                      class="btn btn-secondary px-4"
                    >
                      {option.label}
                    </button>
                  )}
                </For>
                {/* While the answers run, the battle can be ended with no vote. */}
                <Show when={props.battle.phase === 'streaming'}>
                  <button
                    ref={cancelButton}
                    onClick={() => props.onCancel()}
                    class="btn btn-ghost px-4"
                    data-testid="arena-cancel"
                  >
                    Cancel battle
                  </button>
                </Show>
              </div>
            </Show>

            {/* A side did not complete: no vote; a new battle and, unless the
                battle was cancelled, the same prompt again (ARENA-7). */}
            <Show when={ended()}>
              <div
                ref={endedRow}
                class="mt-4 flex items-center justify-center gap-3"
                data-testid="arena-ended"
              >
                <span class="text-sm text-secondary">
                  {cancelled() ? 'Battle cancelled. No vote.' : 'This battle ended. No vote.'}
                </span>
                <Show when={!cancelled()}>
                  <button
                    onClick={() => props.onRetry()}
                    class="btn btn-secondary px-4"
                    data-testid="arena-retry"
                  >
                    Retry
                  </button>
                </Show>
                <button onClick={() => props.onNewBattle()} class="btn btn-primary px-4">
                  New battle
                </button>
              </div>
            </Show>

            <Show when={revealed()}>
              <div class="mt-4 flex items-center justify-center gap-4">
                <span class="text-sm font-medium text-primary">
                  Result: {props.battle.result ? getResultLabel(props.battle.result) : ''}
                </span>
                <button onClick={() => props.onNewBattle()} class="btn btn-primary px-4">
                  New battle
                </button>
              </div>
            </Show>
          </Show>
        </div>
      </div>
    </div>
  );
}
