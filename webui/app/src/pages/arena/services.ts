/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the arena page's ViewModel may reach (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3 and WTA-AREQ10): start a blind battle and vote on it. The route
 * supplies the live services, a story the stand-in (`stand-ins/arena.ts`).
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

/**
 * How one side of a battle ended without completing (ArenaMode.md § When an
 * answer does not complete): the provider or its session failed, the side ran
 * out of time, or the user cancelled the battle. `reason` is shown in the
 * side's pane in place of its answer.
 */
export interface ArenaSideEnd {
  end: 'failed' | 'timed-out' | 'cancelled';
  reason: string;
}

/**
 * The two anonymous answers. A side that did not complete carries its end
 * (`failed` or `timed-out`); the battle then ends with no vote.
 */
export interface ArenaBattleAnswers {
  responseA: string;
  responseB: string;
  failureA?: ArenaSideFailure;
  failureB?: ArenaSideFailure;
}

/** A side's end the services report: only the user cancels a battle. */
export type ArenaSideFailure = ArenaSideEnd & { end: 'failed' | 'timed-out' };

/** What a vote reveals: the two models and their rating changes. */
export interface ArenaReveal {
  revealedModelA: string;
  revealedModelB: string;
  eloChangeA: number;
  eloChangeB: number;
}

export interface ArenaServices {
  startBattle: (request: ArenaBattleRequest) => Promise<ArenaBattleAnswers>;
  vote: (result: ArenaBattleResult) => Promise<ArenaReveal>;
}
