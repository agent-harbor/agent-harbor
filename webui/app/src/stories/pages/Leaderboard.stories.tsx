/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Leaderboard page stories (specs/WebUI-Testing-Architecture.md, WTA-AREQ5):
 * every story renders the production LeaderboardPageView driven by the
 * production createLeaderboardPageVM over the stand-in ratings
 * (`stand-ins/arena.ts`), in the app frame. A story is an initial filter
 * state; changing the category or language reads that category's ratings.
 * The loading and error stories use a stand-in that never answers or always
 * fails (ARENA-29).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { LeaderboardPageView } from '../../pages/leaderboard/LeaderboardPageView';
import {
  createLeaderboardPageVM,
  type LeaderboardPageOptions,
} from '../../pages/leaderboard/leaderboard-page-vm';
import { standInServices } from '../../stand-ins';
import {
  createStandInLeaderboardServices,
  type StandInLeaderboardOptions,
} from '../../stand-ins/arena';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';

/** The page over the stand-in, in the app frame, as routes/(app).tsx renders it. */
function page(options: LeaderboardPageOptions, stand: StandInLeaderboardOptions = {}) {
  const vm = createLeaderboardPageVM(
    standInServices(createStandInLeaderboardServices(stand)),
    options,
  );
  return (
    <StorybookProviders>
      <AppPageFrame title="Leaderboard">
        <LeaderboardPageView {...vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Leaderboard',
  component: LeaderboardPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof LeaderboardPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

export const CodingLeaderboard: Story = {
  render: () => page({ category: 'coding', language: 'rust' }),
};

export const ChatLeaderboard: Story = { render: () => page({ category: 'chat' }) };

export const DeepThinkingLeaderboard: Story = {
  render: () => page({ category: 'deep-thinking' }),
};

export const EmptyLeaderboard: Story = {
  render: () => page({ category: 'coding' }, { empty: true }),
};

export const ResearchLeaderboard: Story = { render: () => page({ category: 'research' }) };

export const SortedByWinRate: Story = {
  render: () => page({ category: 'coding', sort: { column: 'winRate', direction: 'descending' } }),
};

export const Loading: Story = {
  render: () => page({ category: 'coding' }, { pending: true }),
};

export const Error: Story = {
  render: () =>
    page({ category: 'coding' }, { failWith: 'The hub answered 503 Service Unavailable' }),
};
