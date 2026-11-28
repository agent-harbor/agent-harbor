/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The leaderboard page's live services. The REST server serves no arena
 * routes yet (`GET /api/v1/arena/leaderboard` has a client method,
 * `apiClient.getLeaderboard`, and no handler in crates/ah-rest-server), so
 * the live read is the empty leaderboard the page shows today; wiring it to
 * the client is this module's change alone once the route exists.
 */

import type { LeaderboardServices } from './services';

export function createLiveLeaderboardServices(): LeaderboardServices {
  return {
    readLeaderboard: async () => ({ ratings: [], totalBattles: 0, lastUpdated: '' }),
  };
}
