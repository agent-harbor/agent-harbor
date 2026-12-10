/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The arena and leaderboard page ViewModels (WTA-AREQ3) over their stand-in
 * services: a battle runs idle → streaming → voting → revealed, a stale
 * battle's answers are dropped, and the leaderboard reads the chosen
 * category's ratings, a new category resetting the language.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { createArenaPageVM } from '../arena/arena-page-vm';
import type { ArenaServices } from '../arena/services';
import { createLeaderboardPageVM } from '../leaderboard/leaderboard-page-vm';
import {
  CHAT_RATINGS,
  CODING_RATINGS,
  TCP_UDP_ANSWER_A,
  createStandInArenaServices,
  createStandInLeaderboardServices,
} from '../../stand-ins/arena';

const settle = () => new Promise(resolve => setTimeout(resolve, 0));

describe('createArenaPageVM', () => {
  it('runs a battle through the services: streaming, voting, revealed', async () => {
    await createRoot(async dispose => {
      const vm = createArenaPageVM(createStandInArenaServices());
      vm.onBattle();
      expect(vm.battle.phase).toBe('idle'); // no prompt, no battle
      vm.onPromptInput('Which is faster?');
      vm.onBattle();
      expect(vm.battle.phase).toBe('streaming');
      await settle();
      expect(vm.battle.phase).toBe('voting');
      expect(vm.battle.responseA).toBe(TCP_UDP_ANSWER_A);
      vm.onVote('model_b');
      expect(vm.battle.phase).toBe('revealed');
      await settle();
      expect(vm.battle.revealedModelB).toBe('Claude Opus 4.6');
      expect(vm.battle.eloChangeB).toBe(12);
      vm.onNewBattle();
      expect(vm.prompt).toBe('');
      expect(vm.battle.phase).toBe('idle');
      dispose();
    });
  });

  it('drops the answers of a battle that was abandoned', async () => {
    await createRoot(async dispose => {
      let answer: (a: { responseA: string; responseB: string }) => void = () => {};
      const services: ArenaServices = {
        startBattle: () => new Promise(resolve => (answer = resolve)),
        vote: createStandInArenaServices().vote,
      };
      const vm = createArenaPageVM(services, { prompt: 'first' });
      vm.onBattle();
      vm.onNewBattle();
      answer({ responseA: 'late', responseB: 'late' });
      await settle();
      expect(vm.battle.phase).toBe('idle');
      dispose();
    });
  });
});

describe('createLeaderboardPageVM', () => {
  it('reads the chosen category; a new category resets the language', async () => {
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(createStandInLeaderboardServices(), {
        category: 'coding',
        language: 'rust',
      });
      await settle();
      expect(vm.rows.map(row => row.rating)).toEqual(CODING_RATINGS);
      vm.onCategoryChange('chat');
      expect(vm.language).toBe('all');
      await settle();
      expect(vm.rows.map(row => row.rating)).toEqual(CHAT_RATINGS);
      dispose();
    });
  });

  it('shows no ratings when there are none', async () => {
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(createStandInLeaderboardServices({ empty: true }));
      await settle();
      expect(vm.status).toBe('empty');
      expect(vm.rows).toEqual([]);
      expect(vm.totalBattles).toBe(0);
      dispose();
    });
  });
});
