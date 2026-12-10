/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The arena page's ViewModel (WTA-AREQ3): the battle's settings, the prompt
 * and the battle's phase (idle → streaming → voting → revealed). Starting a
 * battle asks the services for both answers; voting asks them for the reveal;
 * a new battle clears the prompt and returns to idle.
 *
 * A battle in which a side does not complete ends (`ended`) with no vote
 * (ArenaMode.md § When an answer does not complete): a rejected start fails
 * both sides with its message, a side the services report failed or timed out
 * says so, a start that answers nothing within the time-out times out both,
 * and Cancel ends a running battle. Nothing is revealed; Retry asks again with
 * the same prompt, except after a cancel.
 */

import type {
  ArenaBattleResult,
  ArenaCategory,
  ArenaMode,
  ThinkingLevel,
} from '@agent-harbor/rest-client';
import { createSignal, getOwner, onCleanup } from 'solid-js';

import type { ArenaPageViewProps, BattleState } from './ArenaPageView';
import type { ArenaBattleAnswers, ArenaServices, ArenaSideEnd } from './services';

export interface ArenaPageOptions {
  category?: ArenaCategory;
  mode?: ArenaMode;
  thinkingLevel?: ThinkingLevel;
  prompt?: string;
  /** The battle to open on (a story's state); absent: idle. */
  battle?: BattleState;
  /** How long a started battle may wait for its answers; default {@link BATTLE_TIMEOUT_MS}. */
  timeoutMs?: number;
}

export type ArenaPageVM = ArenaPageViewProps;

/**
 * How long a battle waits for both answers before it times out. ArenaMode.md
 * names the time-out but not its length; ten minutes leaves a Deep Think or
 * coding answer room to finish.
 */
export const BATTLE_TIMEOUT_MS = 10 * 60 * 1000;

const IDLE: BattleState = { phase: 'idle', prompt: '', responseA: '', responseB: '' };

/** A rejected start's reason: its message, or a general one when it has none. */
function failureReason(error: unknown): string {
  const message = error instanceof Error ? error.message : typeof error === 'string' ? error : '';
  return message.trim() || 'The battle could not be started.';
}

/** "No answer within 10 minutes." for a time-out of `ms`. */
function timeoutReason(ms: number): string {
  const count = (n: number, unit: string) => `${n} ${unit}${n === 1 ? '' : 's'}`;
  const span =
    ms >= 60_000 && ms % 60_000 === 0
      ? count(ms / 60_000, 'minute')
      : count(Math.round(ms / 1000), 'second');
  return `No answer within ${span}.`;
}

export function createArenaPageVM(
  services: ArenaServices,
  options: ArenaPageOptions = {},
): ArenaPageVM {
  const [category, setCategory] = createSignal<ArenaCategory>(options.category ?? 'chat');
  const [mode, setMode] = createSignal<ArenaMode>(options.mode ?? 'balanced');
  const [thinkingLevel, setThinkingLevel] = createSignal<ThinkingLevel>(
    options.thinkingLevel ?? 'instant',
  );
  const [prompt, setPrompt] = createSignal(options.prompt ?? options.battle?.prompt ?? '');
  const [battle, setBattle] = createSignal<BattleState>(options.battle ?? IDLE);
  const timeoutMs = options.timeoutMs ?? BATTLE_TIMEOUT_MS;

  // Only the newest start may answer: a new battle, a retry, a cancel or a
  // time-out moves the generation on, and an older start's answer is dropped.
  let generation = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const stopTimer = () => {
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
  };
  if (getOwner()) onCleanup(stopTimer);

  /** Ends the running battle: each side that did not complete with its end. */
  const end = (endA: ArenaSideEnd | undefined, endB: ArenaSideEnd | undefined) => {
    generation += 1;
    stopTimer();
    setBattle(prev => ({
      ...prev,
      phase: 'ended',
      ...(endA ? { endA } : {}),
      ...(endB ? { endB } : {}),
    }));
  };

  const start = (text: string) => {
    generation += 1;
    const current = generation;
    stopTimer();
    setBattle({ phase: 'streaming', prompt: text, responseA: '', responseB: '' });
    timer = setTimeout(() => {
      if (current !== generation) return;
      const timedOut: ArenaSideEnd = { end: 'timed-out', reason: timeoutReason(timeoutMs) };
      end(timedOut, timedOut);
    }, timeoutMs);
    // A start that throws instead of rejecting fails the battle the same way.
    let answers: Promise<ArenaBattleAnswers>;
    try {
      answers = services.startBattle({
        prompt: text,
        category: category(),
        mode: mode(),
        thinkingLevel: thinkingLevel(),
      });
    } catch (error: unknown) {
      answers = Promise.reject(error);
    }
    answers.then(
      ({ responseA, responseB, failureA, failureB }) => {
        // A new battle, a retry, a cancel or the time-out came first.
        if (current !== generation) return;
        if (failureA || failureB) {
          setBattle(prev => ({ ...prev, responseA, responseB }));
          end(failureA, failureB);
          return;
        }
        stopTimer();
        setBattle(prev => ({ ...prev, phase: 'voting', responseA, responseB }));
      },
      (error: unknown) => {
        if (current !== generation) return;
        const failed: ArenaSideEnd = { end: 'failed', reason: failureReason(error) };
        end(failed, failed);
      },
    );
  };

  const onBattle = () => {
    const text = prompt();
    if (text.trim().length === 0 || battle().phase !== 'idle') return;
    start(text);
  };

  const onVote = (result: ArenaBattleResult) => {
    // The vote needs both sides completed.
    if (battle().phase !== 'voting') return;
    setBattle(prev => ({ ...prev, phase: 'revealed', result }));
    // A reveal that answers after a new battle began is the old battle's.
    const current = generation;
    void services.vote(result).then(reveal => {
      if (current === generation) setBattle(prev => ({ ...prev, ...reveal }));
    });
  };

  const onCancel = () => {
    if (battle().phase !== 'streaming') return;
    const cancelled: ArenaSideEnd = { end: 'cancelled', reason: 'Cancelled before it answered.' };
    end(cancelled, cancelled);
  };

  /** Whether the ended battle may be asked again: a failure or a time-out, not a cancel. */
  const retryable = (state: BattleState) =>
    state.phase === 'ended' && state.endA?.end !== 'cancelled' && state.endB?.end !== 'cancelled';

  const onRetry = () => {
    const state = battle();
    if (!retryable(state)) return;
    start(state.prompt);
  };

  const onNewBattle = () => {
    generation += 1;
    stopTimer();
    setPrompt('');
    setBattle(IDLE);
  };

  // The View's props, as getters so the View follows the state.
  return {
    get category() {
      return category();
    },
    get mode() {
      return mode();
    },
    get thinkingLevel() {
      return thinkingLevel();
    },
    get prompt() {
      return prompt();
    },
    get battle() {
      return battle();
    },
    onCategoryChange: setCategory,
    onModeChange: setMode,
    onThinkingLevelChange: setThinkingLevel,
    onPromptInput: setPrompt,
    onBattle,
    onVote,
    onCancel,
    onRetry,
    onNewBattle,
  };
}
