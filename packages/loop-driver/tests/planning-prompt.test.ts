/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for planning prompt augmentation.
 */

import { describe, expect, it } from 'vitest';
import { buildPlanningPrompt } from '../src/prompts/planning-prompt.js';

describe('buildPlanningPrompt', () => {
  it('includes external research and planning briefs when provided', () => {
    const prompt = buildPlanningPrompt({
      taskPrompt: 'Implement a Rust parser',
      workspace: '/tmp/workspace',
      statusFilePath: '/tmp/workspace/.status.org',
      planningHints: {
        suggestedMilestones: ['M1: Parser core'],
        estimatedComplexity: 'medium',
      },
      researchBrief: 'Research says to prioritize round-trip parsing tests.',
      planningBrief: 'Plan says to split parsing and CLI milestones.',
    });

    expect(prompt).toContain('External Research Brief');
    expect(prompt).toContain('External Planning Brief');
    expect(prompt).toContain('round-trip parsing tests');
    expect(prompt).toContain('split parsing and CLI milestones');
  });
});
