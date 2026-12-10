/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the arena page's ViewModel may reach (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3 and WTA-AREQ10): start a blind battle and vote on it. The route
 * supplies the live services, a story the stand-in (`stand-ins/arena.ts`).
 *
 * Each side of a battle ends completed, failed or timed out
 * (specs/ArenaMode.md § When an answer does not complete). The services report
 * a side's end with its answer; a `startBattle` that rejects ended both sides:
 * timed out when the rejection is a `DOMException` named `TimeoutError` (what
 * a fetch bounded by `AbortSignal.timeout` rejects with,
 * https://developer.mozilla.org/en-US/docs/Web/API/AbortSignal/timeout_static),
 * failed otherwise.
 */

import type {
  ArenaBattleResult,
  ArenaCategory,
  ArenaMode,
  ThinkingLevel,
} from '@agent-harbor/rest-client';

export interface ArenaBattleRequest {
  prompt: string;
  category: ArenaCategory;
  mode: ArenaMode;
  thinkingLevel: ThinkingLevel;
}

/** How one side of a battle ended, as the services report it. */
export type ArenaSideEnd =
  | { kind: 'completed' }
  /** The provider returned an error, or the session or stream broke. */
  | { kind: 'failed'; reason: string }
  | { kind: 'timed-out'; reason?: string };

/** The two anonymous answers and how each side ended. */
export interface ArenaBattleAnswers {
  responseA: string;
  responseB: string;
  /** Side A's end; absent: completed. */
  endA?: ArenaSideEnd;
  /** Side B's end; absent: completed. */
  endB?: ArenaSideEnd;
}

/** What a vote reveals: the two models and their rating changes. */
export interface ArenaReveal {
  revealedModelA: string;
  revealedModelB: string;
  eloChangeA: number;
  eloChangeB: number;
}

export interface ArenaServices {
  /**
   * Both sides' answers. `signal` aborts when the user cancels the battle, the
   * page's own bound runs out or the battle is abandoned: the services stop
   * the battle's sessions; the page ignores whatever they answer afterwards.
   */
  startBattle: (request: ArenaBattleRequest, signal?: AbortSignal) => Promise<ArenaBattleAnswers>;
  vote: (result: ArenaBattleResult) => Promise<ArenaReveal>;
}
