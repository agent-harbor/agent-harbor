/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The arena and leaderboard pages' stand-in services (WTA-AREQ10): the
 * ratings of each category (synthetic, realistic figures) and a battle whose
 * two answers arrive at once.
 */

import type { ArenaBattleResult, ArenaCategory, ModelRating } from '@agent-harbor/rest-client';

import type { ArenaServices } from '../pages/arena/services';
import type { LeaderboardData, LeaderboardServices } from '../pages/leaderboard/services';

export const CODING_RATINGS: ModelRating[] = [
  {
    modelId: 'claude-opus-4.6',
    modelName: 'Claude Opus 4.6',
    provider: 'Anthropic',
    elo: 1687,
    battles: 342,
    wins: 244,
    losses: 72,
    ties: 26,
    trend: 23,
  },
  {
    modelId: 'gpt-5.2',
    modelName: 'GPT-5.2',
    provider: 'OpenAI',
    elo: 1654,
    battles: 298,
    wins: 203,
    losses: 76,
    ties: 19,
    trend: 8,
  },
  {
    modelId: 'gemini-ultra-2.0',
    modelName: 'Gemini Ultra 2.0',
    provider: 'Google',
    elo: 1612,
    battles: 256,
    wins: 160,
    losses: 80,
    ties: 16,
    trend: -5,
  },
  {
    modelId: 'grok-3',
    modelName: 'Grok 3',
    provider: 'xAI',
    elo: 1589,
    battles: 187,
    wins: 111,
    losses: 65,
    ties: 11,
    trend: 12,
  },
  {
    modelId: 'claude-sonnet-4.6',
    modelName: 'Claude Sonnet 4.6',
    provider: 'Anthropic',
    elo: 1534,
    battles: 412,
    wins: 230,
    losses: 158,
    ties: 24,
    trend: -2,
  },
  {
    modelId: 'codex',
    modelName: 'Codex',
    provider: 'OpenAI',
    elo: 1521,
    battles: 367,
    wins: 199,
    losses: 148,
    ties: 20,
    trend: 5,
  },
  {
    modelId: 'qwen-3',
    modelName: 'Qwen 3',
    provider: 'Alibaba',
    elo: 1498,
    battles: 143,
    // Few battles against weaker models: the best win rate at rank 7, so a
    // sort by win rate reorders the table (`pages-leaderboard--sorted-by-win-rate`).
    wins: 104,
    losses: 31,
    ties: 8,
    trend: 15,
  },
  {
    modelId: 'deepseek-v3',
    modelName: 'DeepSeek V3',
    provider: 'DeepSeek',
    elo: 1487,
    battles: 198,
    wins: 97,
    losses: 88,
    ties: 13,
    trend: -3,
  },
];

export const CHAT_RATINGS: ModelRating[] = [
  {
    modelId: 'claude-opus-4.6',
    modelName: 'Claude Opus 4.6',
    provider: 'Anthropic',
    elo: 1672,
    battles: 289,
    wins: 198,
    losses: 68,
    ties: 23,
    trend: 18,
  },
  {
    modelId: 'gpt-5.2',
    modelName: 'GPT-5.2',
    provider: 'OpenAI',
    elo: 1648,
    battles: 265,
    wins: 176,
    losses: 72,
    ties: 17,
    trend: 5,
  },
  {
    modelId: 'gemini-ultra-2.0',
    modelName: 'Gemini Ultra 2.0',
    provider: 'Google',
    elo: 1598,
    battles: 221,
    wins: 132,
    losses: 76,
    ties: 13,
    trend: -8,
  },
  {
    modelId: 'grok-3',
    modelName: 'Grok 3',
    provider: 'xAI',
    elo: 1567,
    battles: 178,
    wins: 99,
    losses: 68,
    ties: 11,
    trend: 10,
  },
  {
    modelId: 'claude-sonnet-4.6',
    modelName: 'Claude Sonnet 4.6',
    provider: 'Anthropic',
    elo: 1543,
    battles: 356,
    wins: 195,
    losses: 138,
    ties: 23,
    trend: 3,
  },
  {
    modelId: 'qwen-3',
    modelName: 'Qwen 3',
    provider: 'Alibaba',
    elo: 1502,
    battles: 134,
    wins: 67,
    losses: 59,
    ties: 8,
    trend: 7,
  },
  {
    modelId: 'deepseek-v3',
    modelName: 'DeepSeek V3',
    provider: 'DeepSeek',
    elo: 1491,
    battles: 167,
    wins: 80,
    losses: 78,
    ties: 9,
    trend: -1,
  },
  {
    modelId: 'codex',
    modelName: 'Codex',
    provider: 'OpenAI',
    elo: 1465,
    battles: 98,
    wins: 42,
    losses: 50,
    ties: 6,
    trend: -4,
  },
];

export const DEEP_THINKING_RATINGS: ModelRating[] = [
  {
    modelId: 'chatgpt-pro-o3',
    modelName: 'ChatGPT Pro o3',
    provider: 'OpenAI',
    elo: 1645,
    battles: 156,
    wins: 102,
    losses: 41,
    ties: 13,
    trend: 14,
  },
  {
    modelId: 'gemini-deepthink',
    modelName: 'Gemini DeepThink',
    provider: 'Google',
    elo: 1623,
    battles: 143,
    wins: 91,
    losses: 40,
    ties: 12,
    trend: 6,
  },
  {
    modelId: 'claude-extended',
    modelName: 'Claude Extended',
    provider: 'Anthropic',
    elo: 1601,
    battles: 138,
    wins: 84,
    losses: 42,
    ties: 12,
    trend: 9,
  },
  {
    modelId: 'grok-heavy',
    modelName: 'Grok Heavy',
    provider: 'xAI',
    elo: 1578,
    battles: 121,
    wins: 70,
    losses: 42,
    ties: 9,
    trend: -2,
  },
];

export const RESEARCH_RATINGS: ModelRating[] = [
  {
    modelId: 'gemini-deep-research',
    modelName: 'Gemini Deep Research',
    provider: 'Google',
    elo: 1638,
    battles: 174,
    wins: 109,
    losses: 52,
    ties: 13,
    trend: 11,
  },
  {
    modelId: 'claude-opus-4.6',
    modelName: 'Claude Opus 4.6',
    provider: 'Anthropic',
    elo: 1626,
    battles: 188,
    wins: 113,
    losses: 61,
    ties: 14,
    trend: 16,
  },
  {
    modelId: 'chatgpt-deep-research',
    modelName: 'ChatGPT Deep Research',
    provider: 'OpenAI',
    elo: 1609,
    battles: 166,
    wins: 96,
    losses: 58,
    ties: 12,
    trend: -4,
  },
  {
    modelId: 'grok-3',
    modelName: 'Grok 3',
    provider: 'xAI',
    elo: 1552,
    battles: 119,
    wins: 61,
    losses: 51,
    ties: 7,
    trend: 3,
  },
  {
    modelId: 'deepseek-v3',
    modelName: 'DeepSeek V3',
    provider: 'DeepSeek',
    elo: 1503,
    battles: 97,
    wins: 46,
    losses: 45,
    ties: 6,
    trend: 0,
  },
];

const LAST_UPDATED = '2026-04-16 10:30 UTC';

/** Each category's leaderboard. */
export const STAND_IN_LEADERBOARDS: Partial<Record<ArenaCategory, LeaderboardData>> = {
  coding: { ratings: CODING_RATINGS, totalBattles: 2203, lastUpdated: LAST_UPDATED },
  chat: { ratings: CHAT_RATINGS, totalBattles: 1708, lastUpdated: LAST_UPDATED },
  research: { ratings: RESEARCH_RATINGS, totalBattles: 744, lastUpdated: LAST_UPDATED },
  'deep-thinking': {
    ratings: DEEP_THINKING_RATINGS,
    totalBattles: 558,
    lastUpdated: LAST_UPDATED,
  },
};

/** What the leaderboard's stand-in answers: each category's ratings, none, no answer, or a failure. */
export interface StandInLeaderboardOptions {
  /** Every read returns no ratings (the empty state). */
  empty?: boolean;
  /** No read ever settles (the loading state). */
  pending?: boolean;
  /** Every read fails with this message (the error state). */
  fail?: string;
}

/** The leaderboard's stand-in: each category's ratings, none at all, no answer, or a failure. */
export function createStandInLeaderboardServices(
  options: StandInLeaderboardOptions = {},
): LeaderboardServices {
  return {
    readLeaderboard: ({ category }) => {
      if (options.pending) return new Promise(() => {});
      if (options.fail !== undefined) return Promise.reject(new Error(options.fail));
      return Promise.resolve(
        (options.empty ? undefined : STAND_IN_LEADERBOARDS[category]) ?? {
          ratings: [],
          totalBattles: 0,
          lastUpdated: '',
        },
      );
    },
  };
}

export const TCP_UDP_PROMPT =
  'Explain the difference between TCP and UDP, and when you would choose each one.';

/** One battle's two answers, shown while voting and after the vote. */
export const TCP_UDP_ANSWER_A =
  'TCP (Transmission Control Protocol) is a connection-oriented protocol that ensures reliable, ordered delivery of data. It establishes a connection via a three-way handshake before transmitting data and includes mechanisms for error detection, retransmission, and flow control.\n\nUDP (User Datagram Protocol) is connectionless and provides no guarantees about delivery order or reliability. It sends datagrams without establishing a connection first.\n\nChoose TCP when you need reliability: web browsing (HTTP/HTTPS), email (SMTP), file transfers (FTP). Choose UDP when speed matters more than reliability: video streaming, online gaming, DNS queries, VoIP.';
export const TCP_UDP_ANSWER_B =
  'TCP and UDP are both transport layer protocols but serve different purposes:\n\n**TCP** provides reliable, ordered data delivery with congestion control. Think of it like registered mail — you get confirmation of delivery. The tradeoff is higher latency due to connection setup and acknowledgment overhead.\n\n**UDP** is a fire-and-forget protocol. It is faster because it skips connection establishment and does not wait for acknowledgments. However, packets can arrive out of order, be duplicated, or get lost entirely.\n\n**When to use TCP:** Any application requiring data integrity — web pages, APIs, database connections, file downloads.\n\n**When to use UDP:** Real-time applications where a dropped packet is better than a delayed one — live video, gaming, IoT sensor data.';

/** The arena's stand-in: both answers at once; the vote reveals two well-known models. */
export function createStandInArenaServices(): ArenaServices {
  return {
    startBattle: async () => ({ responseA: TCP_UDP_ANSWER_A, responseB: TCP_UDP_ANSWER_B }),
    vote: async (result: ArenaBattleResult) => ({
      revealedModelA: 'GPT-5.2',
      revealedModelB: 'Claude Opus 4.6',
      eloChangeA: result === 'model_a' ? 12 : result === 'model_b' ? -12 : 0,
      eloChangeB: result === 'model_b' ? 12 : result === 'model_a' ? -12 : 0,
    }),
  };
}
