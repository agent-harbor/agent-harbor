/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Leaderboard Page
 *
 * Displays ranked model performance across arena categories (Coding, Chat,
 * Research, Deep Thinking). Includes ELO ratings, battle counts, win rates,
 * and trend indicators with filtering by language and time range.
 */

import { Title, Meta } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { LeaderboardPageView } from '../../pages/leaderboard/LeaderboardPageView';
import { createLeaderboardPageVM } from '../../pages/leaderboard/leaderboard-page-vm';
import { useLeaderboardServices } from '../../pages/leaderboard/services-context';

export default function LeaderboardPage() {
  const vm = createLeaderboardPageVM(useLeaderboardServices());
  return (
    <>
      <Title>{format(t`Agent Harbor — Leaderboard`)}</Title>
      <Meta
        name="description"
        content={format(t`LLM model rankings based on arena battle results`)}
      />
      <LeaderboardPageView {...vm} />
    </>
  );
}
