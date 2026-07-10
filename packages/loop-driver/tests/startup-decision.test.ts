/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for automatic Start-Up strategy selection.
 */

import { describe, it, expect } from 'vitest';

import { resolveStartupDecision } from '../src/driver.js';
import { suggestStrategy } from '../src/prompts/startup-prompt.js';

describe('automatic startup decision', () => {
  it('classifies issue-fixing campaign prompts as the curated backlog loop', () => {
    const prompt = `
You are running an Agent Harbor issue-fixing dogfooding campaign.

This is not a one-shot fix. Keep working in repeated focused passes until the
current failing test baseline is green or a real blocker is recorded.
`;

    const suggestion = suggestStrategy(prompt);

    expect(suggestion?.strategy).toBe('CUSTOM');
    expect(suggestion?.reason).toContain('systematic search');

    const decision = resolveStartupDecision({
      prompt,
      maxIterations: 8,
    });

    expect(decision.strategy).toBe('CUSTOM');
    expect(decision.customLoopConfig?.loopType).toBe('curated_backlog');
    expect(decision.customLoopConfig?.maxIterations).toBe(8);
    expect(decision.reasoning).toContain('Auto-selected CUSTOM');
  });

  it('lets an explicit forced strategy override prompt heuristics', () => {
    const decision = resolveStartupDecision({
      prompt: 'Fix all failing tests in repeated focused passes until green.',
      forceStrategy: 'PLANNING',
      maxIterations: 8,
    });

    expect(decision.strategy).toBe('PLANNING');
    expect(decision.customLoopConfig).toBeUndefined();
    expect(decision.reasoning).toContain('forced');
  });

  it('defaults to planning when no stronger prompt signal is detected', () => {
    const decision = resolveStartupDecision({
      prompt: 'Improve the user account settings implementation.',
      maxIterations: 8,
    });

    expect(decision.strategy).toBe('PLANNING');
    expect(decision.reasoning).toContain('no stronger strategy signal');
  });
});
