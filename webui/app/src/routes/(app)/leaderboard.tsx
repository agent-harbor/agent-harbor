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

import { createSignal } from 'solid-js';
import { Title, Meta } from '@solidjs/meta';
import type { ArenaCategory, ModelRating } from '@agent-harbor/rest-client';
import {
  LeaderboardPageView,
  type LeaderboardTimeRange,
} from '../../pages/leaderboard/LeaderboardPageView';

export default function LeaderboardPage() {
  const [category, setCategory] = createSignal<ArenaCategory>('coding');
  const [language, setLanguage] = createSignal<string>('all');
  const [timeRange, setTimeRange] = createSignal<LeaderboardTimeRange>('all');
  const [ratings, _setRatings] = createSignal<ModelRating[]>([]);
  const [totalBattles, _setTotalBattles] = createSignal(0);
  const [lastUpdated, _setLastUpdated] = createSignal('');

  return (
    <>
      <Title>Agent Harbor — Leaderboard</Title>
      <Meta name="description" content="LLM model rankings based on arena battle results" />
      <LeaderboardPageView
        category={category()}
        language={language()}
        timeRange={timeRange()}
        ratings={ratings()}
        totalBattles={totalBattles()}
        lastUpdated={lastUpdated()}
        onCategoryChange={cat => {
          setCategory(cat);
          setLanguage('all');
        }}
        onLanguageChange={setLanguage}
        onTimeRangeChange={setTimeRange}
      />
    </>
  );
}
