/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ7 for the arena and leaderboard pages: the route (its services
 * supplied by the provider) and the page story render the same page. Both are
 * drawn in the story frame over the same stand-in services and reduced to a
 * structural signature (pages/structural-signature.ts); a story in another
 * state is the negative control.
 */

import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import ArenaRoute from '../../routes/(app)/arena';
import LeaderboardRoute from '../../routes/(app)/leaderboard';
import {
  createStandInArenaServices,
  createStandInLeaderboardServices,
} from '../../stand-ins/arena';
import { AppPageFrame } from '../../stories/app-page-frame';
import { StorybookProviders } from '../../stories/MockProviders';
import * as arenaStories from '../../stories/pages/Arena.stories';
import * as leaderboardStories from '../../stories/pages/Leaderboard.stories';
import { ArenaServicesProvider } from '../arena/services-context';
import { LeaderboardServicesProvider } from '../leaderboard/services-context';
import { firstDifference, structuralSignature } from '../structural-signature';

afterEach(cleanup);

async function signatureOf(page: () => JSX.Element, ready: () => void): Promise<string> {
  cleanup();
  const history = createMemoryHistory();
  history.set({ value: '/' });
  render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route path="/" component={page} />
      </MemoryRouter>
    </MetaProvider>
  ));
  await waitFor(ready);
  // The page's region of the frame: the bar's live chips (the executor summary
  // settling) are the shell's, not the page's.
  const frame = await screen.findByTestId('app-frame');
  return structuralSignature(frame.querySelector('main#main')!);
}

const story = (s: { render?: (args: never, context: never) => JSX.Element }) => (): JSX.Element =>
  s.render!({} as never, {} as never);

describe('arena: route and story are the same page', () => {
  const route = (title: string, body: () => JSX.Element) => () => (
    <StorybookProviders>
      <AppPageFrame title={title}>{body()}</AppPageFrame>
    </StorybookProviders>
  );
  const idle = () => expect(screen.getByRole('textbox')).toBeTruthy();

  it('wta_areq7_arena_route_and_empty_story_have_equal_structure', async () => {
    const a = await signatureOf(
      route('Arena', () => (
        <ArenaServicesProvider services={createStandInArenaServices()}>
          <ArenaRoute />
        </ArenaServicesProvider>
      )),
      idle,
    );
    const b = await signatureOf(story(arenaStories.EmptyState), idle);
    expect(a.split('\n').length).toBeGreaterThan(5);
    expect(firstDifference(a, b)).toBeNull();
  });

  it('wta_areq7_an_arena_story_after_the_vote_differs', async () => {
    const a = await signatureOf(
      route('Arena', () => (
        <ArenaServicesProvider services={createStandInArenaServices()}>
          <ArenaRoute />
        </ArenaServicesProvider>
      )),
      idle,
    );
    const b = await signatureOf(story(arenaStories.AfterVote), () =>
      expect(screen.getByText('Claude Opus 4.6')).toBeTruthy(),
    );
    expect(firstDifference(a, b)).not.toBeNull();
  });

  it('wta_areq7_leaderboard_route_and_coding_story_have_equal_structure', async () => {
    const rows = () => expect(screen.getAllByRole('row').length).toBeGreaterThan(2);
    const a = await signatureOf(
      route('Leaderboard', () => (
        <LeaderboardServicesProvider services={createStandInLeaderboardServices()}>
          <LeaderboardRoute />
        </LeaderboardServicesProvider>
      )),
      rows,
    );
    // The route opens on all languages; the coding story on Rust.
    const b = await signatureOf(story(leaderboardStories.CodingLeaderboard), rows);
    // The empty story opens loading (skeleton rows); compare its settled empty state.
    const empty = await signatureOf(story(leaderboardStories.EmptyLeaderboard), () =>
      expect(screen.getByText('No battles yet')).toBeTruthy(),
    );
    expect(a.split('\n').length).toBeGreaterThan(5);
    expect(firstDifference(a, b)).toBeNull();
    expect(firstDifference(a, empty)).not.toBeNull();
  });
});
