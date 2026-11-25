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

/** The two anonymous answers. */
export interface ArenaBattleAnswers {
  responseA: string;
  responseB: string;
}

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
