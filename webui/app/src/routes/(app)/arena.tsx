/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Arena Chat/Research Page
 *
 * Send the same question to two anonymized LLM models and compare their
 * responses side-by-side. After both models respond, vote for a winner
 * to update ELO ratings. Models are revealed only after voting.
 */

import { createSignal } from 'solid-js';
import { Title, Meta } from '@solidjs/meta';
import type {
  ArenaCategory,
  ArenaMode,
  ArenaBattleResult,
  ThinkingLevel,
} from '@agent-harbor/rest-client';
import { ArenaPageView, type BattleState } from '../../pages/arena/ArenaPageView';

export default function ArenaPage() {
  const [category, setCategory] = createSignal<ArenaCategory>('chat');
  const [mode, setMode] = createSignal<ArenaMode>('balanced');
  const [thinkingLevel, setThinkingLevel] = createSignal<ThinkingLevel>('instant');
  const [prompt, setPrompt] = createSignal('');
  const [battle, setBattle] = createSignal<BattleState>({
    phase: 'idle',
    prompt: '',
    responseA: '',
    responseB: '',
  });

  const handleBattle = () => {
    if (prompt().trim().length === 0 || battle().phase !== 'idle') return;
    setBattle({
      phase: 'streaming',
      prompt: prompt(),
      responseA: '',
      responseB: '',
    });
    // In a real implementation, this would call the API and stream responses
  };

  const handleVote = (result: ArenaBattleResult) => {
    setBattle(prev => ({
      ...prev,
      phase: 'revealed',
      result,
      // In a real implementation, these would come from the API response
      revealedModelA: 'Model A (revealed)',
      revealedModelB: 'Model B (revealed)',
      eloChangeA: result === 'model_a' ? 16 : result === 'model_b' ? -16 : 0,
      eloChangeB: result === 'model_b' ? 16 : result === 'model_a' ? -16 : 0,
    }));
  };

  const handleNewBattle = () => {
    setPrompt('');
    setBattle({ phase: 'idle', prompt: '', responseA: '', responseB: '' });
  };

  return (
    <>
      <Title>Agent Harbor — Arena</Title>
      <Meta
        name="description"
        content="Compare LLM responses head-to-head in blind arena battles"
      />
      <ArenaPageView
        category={category()}
        mode={mode()}
        thinkingLevel={thinkingLevel()}
        prompt={prompt()}
        battle={battle()}
        onCategoryChange={setCategory}
        onModeChange={setMode}
        onThinkingLevelChange={setThinkingLevel}
        onPromptInput={setPrompt}
        onBattle={handleBattle}
        onVote={handleVote}
        onNewBattle={handleNewBattle}
      />
    </>
  );
}
