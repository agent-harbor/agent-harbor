/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The arena page's ViewModel (WTA-AREQ3): the battle's settings, the prompt
 * and the battle's phase (idle → streaming → voting → revealed). Starting a
 * battle asks the services for both answers; voting asks them for the reveal;
 * a new battle clears the prompt and returns to idle.
 */

import type {
  ArenaBattleResult,
  ArenaCategory,
  ArenaMode,
  ThinkingLevel,
} from '@agent-harbor/rest-client';
import { createSignal } from 'solid-js';

import type { ArenaPageViewProps, BattleState } from './ArenaPageView';
import type { ArenaServices } from './services';

export interface ArenaPageOptions {
  category?: ArenaCategory;
  mode?: ArenaMode;
  thinkingLevel?: ThinkingLevel;
  prompt?: string;
  /** The battle to open on (a story's state); absent: idle. */
  battle?: BattleState;
}

export type ArenaPageVM = ArenaPageViewProps;

const IDLE: BattleState = { phase: 'idle', prompt: '', responseA: '', responseB: '' };

export function createArenaPageVM(
  services: ArenaServices,
  options: ArenaPageOptions = {},
): ArenaPageVM {
  const [category, setCategory] = createSignal<ArenaCategory>(options.category ?? 'chat');
  const [mode, setMode] = createSignal<ArenaMode>(options.mode ?? 'balanced');
  const [thinkingLevel, setThinkingLevel] = createSignal<ThinkingLevel>(
    options.thinkingLevel ?? 'instant',
  );
  const [prompt, setPrompt] = createSignal(options.prompt ?? options.battle?.prompt ?? '');
  const [battle, setBattle] = createSignal<BattleState>(options.battle ?? IDLE);

  const onBattle = () => {
    const text = prompt();
    if (text.trim().length === 0 || battle().phase !== 'idle') return;
    setBattle({ phase: 'streaming', prompt: text, responseA: '', responseB: '' });
    void services
      .startBattle({
        prompt: text,
        category: category(),
        mode: mode(),
        thinkingLevel: thinkingLevel(),
      })
      .then(answers => {
        // A new battle started meanwhile: the answers are for the old one.
        if (battle().phase !== 'streaming' || battle().prompt !== text) return;
        setBattle(prev => ({ ...prev, phase: 'voting', ...answers }));
      });
  };

  const onVote = (result: ArenaBattleResult) => {
    setBattle(prev => ({ ...prev, phase: 'revealed', result }));
    void services.vote(result).then(reveal => setBattle(prev => ({ ...prev, ...reveal })));
  };

  const onNewBattle = () => {
    setPrompt('');
    setBattle(IDLE);
  };

  // The View's props, as getters so the View follows the state.
  return {
    get category() {
      return category();
    },
    get mode() {
      return mode();
    },
    get thinkingLevel() {
      return thinkingLevel();
    },
    get prompt() {
      return prompt();
    },
    get battle() {
      return battle();
    },
    onCategoryChange: setCategory,
    onModeChange: setMode,
    onThinkingLevelChange: setThinkingLevel,
    onPromptInput: setPrompt,
    onBattle,
    onVote,
    onNewBattle,
  };
}
