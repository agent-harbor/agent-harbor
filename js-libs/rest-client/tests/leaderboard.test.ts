/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

// The live leaderboard read is `GET /api/v1/leaderboard/:category`
// (specs/ArenaMode.md, "Platform API"). The category is part of the path; the
// filters a category offers (specs/WebUI-PRD.md, "Leaderboard Pages") travel
// as camelCase query parameters, as `language` and `timeRange` always have.

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type { LeaderboardResponse } from '../src/types.js';

const BOARD: LeaderboardResponse = {
  category: 'coding',
  ratings: [],
  totalBattles: 0,
  lastUpdated: '2026-12-10T00:00:00Z',
};

function clientWith(fetchMock: ReturnType<typeof vi.fn>): ApiClient {
  return new ApiClient({
    baseUrl: 'http://localhost:8080/api/v1',
    fetch: fetchMock as unknown as typeof fetch,
  });
}

function okFetch() {
  return vi.fn(async () => {
    return new Response(JSON.stringify(BOARD), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  });
}

function requestedUrl(fetchMock: ReturnType<typeof vi.fn>): URL {
  expect(fetchMock).toHaveBeenCalledTimes(1);
  return new URL(String(fetchMock.mock.calls[0]?.[0]));
}

describe('test_rest_client_leaderboard', () => {
  it('reads a category leaderboard from GET /leaderboard/:category', async () => {
    const fetchMock = okFetch();

    const board = await clientWith(fetchMock).getLeaderboard({ category: 'coding' });

    expect(board).toEqual(BOARD);
    const url = requestedUrl(fetchMock);
    expect(url.pathname).toBe('/api/v1/leaderboard/coding');
    expect([...url.searchParams.keys()]).toEqual([]);
    const init = fetchMock.mock.calls[0]?.[1] as RequestInit | undefined;
    expect(init?.method ?? 'GET').toBe('GET');
  });

  it('sends the coding filters as camelCase query parameters', async () => {
    const fetchMock = okFetch();

    await clientWith(fetchMock).getLeaderboard({
      category: 'coding',
      language: 'rust',
      taskType: 'bug-fix',
      timeRange: '30d',
    });

    const url = requestedUrl(fetchMock);
    expect(url.pathname).toBe('/api/v1/leaderboard/coding');
    expect(Object.fromEntries(url.searchParams)).toEqual({
      language: 'rust',
      taskType: 'bug-fix',
      timeRange: '30d',
    });
  });

  it('sends the chat question complexity and the research type', async () => {
    const chatFetch = okFetch();
    await clientWith(chatFetch).getLeaderboard({
      category: 'chat',
      questionComplexity: 'simple-qa',
      timeRange: '7d',
    });
    const chatUrl = requestedUrl(chatFetch);
    expect(chatUrl.pathname).toBe('/api/v1/leaderboard/chat');
    expect(Object.fromEntries(chatUrl.searchParams)).toEqual({
      questionComplexity: 'simple-qa',
      timeRange: '7d',
    });

    const researchFetch = okFetch();
    await clientWith(researchFetch).getLeaderboard({
      category: 'research',
      researchType: 'literature-review',
    });
    const researchUrl = requestedUrl(researchFetch);
    expect(researchUrl.pathname).toBe('/api/v1/leaderboard/research');
    expect(Object.fromEntries(researchUrl.searchParams)).toEqual({
      researchType: 'literature-review',
    });
  });

  it('leaves out a filter set to all, since all is no filter', async () => {
    const fetchMock = okFetch();

    await clientWith(fetchMock).getLeaderboard({
      category: 'coding',
      language: 'all',
      taskType: 'all',
      timeRange: 'all',
    });

    expect([...requestedUrl(fetchMock).searchParams.keys()]).toEqual([]);
  });
});
