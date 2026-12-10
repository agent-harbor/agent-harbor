/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The arena page's ViewModel (WTA-AREQ3): the battle's settings, the prompt
 * and the battle's phase (idle → streaming → voting → revealed, or
 * streaming → ended). Starting a battle asks the services for both answers;
 * voting asks them for the reveal; a new battle clears the prompt and returns
 * to idle.
 *
 * Each side ends completed, failed or timed out, and the user may cancel a
 * battle while it streams (specs/ArenaMode.md § When an answer does not
 * complete). Only a battle whose sides both completed reaches the vote; any
 * other ends, with each side's end recorded, no vote and nothing revealed,
 * and offers New battle and, unless cancelled, Retry: the same prompt as a
 * new battle (arena-leaderboard.md ARENA-7), with the settings the battle
 * started with (category, mode, thinking level), which the page shows again.
 */

import type {
  ArenaBattleResult,
  ArenaCategory,
  ArenaMode,
  ThinkingLevel,
} from '@agent-harbor/rest-client';
import { createSignal, getOwner, onCleanup } from 'solid-js';

import {
  battleOffersRetry,
  type ArenaPageViewProps,
  type BattleSideEnd,
  type BattleState,
} from './ArenaPageView';
import type {
  ArenaBattleAnswers,
  ArenaBattleRequest,
  ArenaServices,
  ArenaSideEnd,
} from './services';

export interface ArenaPageOptions {
  category?: ArenaCategory;
  mode?: ArenaMode;
  thinkingLevel?: ThinkingLevel;
  prompt?: string;
  /** The battle to open on (a story's state); absent: idle. */
  battle?: BattleState;
  /**
   * How long the page waits for both answers before it ends the battle as
   * timed out and aborts the start. Absent: the page sets no bound of its
   * own, and a time-out is the services' to report.
   */
  timeoutMs?: number;
}

export type ArenaPageVM = ArenaPageViewProps;

const IDLE: BattleState = { phase: 'idle', prompt: '', responseA: '', responseB: '' };
const COMPLETED: ArenaSideEnd = { kind: 'completed' };
const CANCELLED: BattleSideEnd = { kind: 'cancelled' };

/** Why a start failed, in words for the side's pane. */
function failureReason(error: unknown): string {
  if (error instanceof Error && error.message.trim().length > 0) return error.message;
  if (typeof error === 'string' && error.trim().length > 0) return error;
  return 'The battle could not be started.';
}

/**
 * The end of both sides of a start that rejected: a `TimeoutError`
 * (https://webidl.spec.whatwg.org/#timeouterror) is a time-out, anything else
 * a failure.
 */
function endOfRejectedStart(error: unknown): ArenaSideEnd {
  if (error instanceof DOMException && error.name === 'TimeoutError') {
    return error.message.trim().length > 0
      ? { kind: 'timed-out', reason: error.message }
      : { kind: 'timed-out' };
  }
  return { kind: 'failed', reason: failureReason(error) };
}

/** The battle in flight: what aborts it and what bounds it. */
interface Attempt {
  controller: AbortController;
  timer: ReturnType<typeof setTimeout> | undefined;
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

  // Only the current attempt's answer may change the battle: an abandoned,
  // cancelled or retried attempt's late answer (same prompt or not) is dropped.
  let current: Attempt | undefined;
  // The last battle's request, as it started: what Retry replays.
  let lastRequest: ArenaBattleRequest | undefined;

  /** Forgets the current attempt; aborts it with `reason` when given. */
  const release = (reason?: unknown) => {
    const attempt = current;
    current = undefined;
    if (!attempt) return;
    clearTimeout(attempt.timer);
    if (reason !== undefined) attempt.controller.abort(reason);
  };

  const finish = (
    attempt: Attempt,
    endA: BattleSideEnd,
    endB: BattleSideEnd,
    answers?: ArenaBattleAnswers,
  ) => {
    if (current !== attempt) return;
    release();
    const responses = answers ? { responseA: answers.responseA, responseB: answers.responseB } : {};
    const bothCompleted = endA.kind === 'completed' && endB.kind === 'completed';
    setBattle(prev => ({
      ...prev,
      ...responses,
      phase: bothCompleted ? 'voting' : 'ended',
      endA,
      endB,
    }));
  };

  const start = (request: ArenaBattleRequest) => {
    release(new DOMException('A new battle replaced this one.', 'AbortError'));
    const attempt: Attempt = { controller: new AbortController(), timer: undefined };
    current = attempt;
    lastRequest = request;
    setBattle({ phase: 'streaming', prompt: request.prompt, responseA: '', responseB: '' });

    const { signal } = attempt.controller;
    if (options.timeoutMs !== undefined) {
      const seconds = Math.round(options.timeoutMs / 1000);
      attempt.timer = setTimeout(
        () =>
          attempt.controller.abort(
            new DOMException(`No answer within ${seconds} s.`, 'TimeoutError'),
          ),
        options.timeoutMs,
      );
    }
    // An abort ends the wait even when the services ignore the signal.
    const aborted = new Promise<never>((_, reject) =>
      signal.addEventListener('abort', () => reject(signal.reason), { once: true }),
    );
    let answers: Promise<ArenaBattleAnswers>;
    try {
      answers = services.startBattle(request, signal);
    } catch (error) {
      answers = Promise.reject(error);
    }
    void Promise.race([answers, aborted]).then(
      result => finish(attempt, result.endA ?? COMPLETED, result.endB ?? COMPLETED, result),
      (error: unknown) => {
        const end = endOfRejectedStart(error);
        finish(attempt, end, end);
      },
    );
  };

  const onBattle = () => {
    const text = prompt();
    if (text.trim().length === 0 || battle().phase !== 'idle') return;
    start({ prompt: text, category: category(), mode: mode(), thinkingLevel: thinkingLevel() });
  };

  const onCancel = () => {
    if (battle().phase !== 'streaming') return;
    release(new DOMException('The battle was cancelled.', 'AbortError'));
    setBattle(prev => ({ ...prev, phase: 'ended', endA: CANCELLED, endB: CANCELLED }));
  };

  const onRetry = () => {
    const ended = battle();
    if (!battleOffersRetry(ended)) return;
    // The ended battle's own request; a battle the page opened on (a story's
    // state) has none, and replays its prompt with the settings shown.
    const request: ArenaBattleRequest =
      lastRequest?.prompt === ended.prompt
        ? lastRequest
        : {
            prompt: ended.prompt,
            category: category(),
            mode: mode(),
            thinkingLevel: thinkingLevel(),
          };
    setPrompt(request.prompt);
    setCategory(request.category);
    setMode(request.mode);
    setThinkingLevel(request.thinkingLevel);
    start(request);
  };

  const onVote = (result: ArenaBattleResult) => {
    // The vote needs both sides completed: only a battle in voting has it.
    if (battle().phase !== 'voting') return;
    setBattle(prev => ({ ...prev, phase: 'revealed', result }));
    void services.vote(result).then(reveal => setBattle(prev => ({ ...prev, ...reveal })));
  };

  const onNewBattle = () => {
    release(new DOMException('The battle was abandoned.', 'AbortError'));
    setPrompt('');
    setBattle(IDLE);
  };

  // A page that goes away stops its battle and its bound.
  if (getOwner()) onCleanup(() => release(new DOMException('The page closed.', 'AbortError')));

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
    onNewBattle,
    onRetry,
    onCancel,
  };
}
