/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Deliverable rows addressed without being implemented
 * (ah-lib/specs/Milestones-Files.md "Deliverable Rows") as the agent prompts
 * show them. No mocks: the real prompt builders on an in-memory milestone.
 */

import { describe, it, expect } from 'vitest';
import type { Milestone, StatusFile } from '@agent-harbor/milestones-file';
import { ADDRESSED_LINE_RULE, formatDeliverableLines } from '../src/prompts/deliverables.js';
import { buildImplementationPrompt } from '../src/prompts/implementation-prompt.js';
import { buildContextSection } from '../src/prompts/coordinator-prompt.js';

const milestone: Milestone = {
  id: 'M7',
  name: 'Drive providers',
  status: 'in_progress',
  deliverables: [
    { description: 'driven against OpenAI', completed: true },
    {
      description: 'driven against Gemini',
      completed: true,
      addressed: 'finding (decided 2026-11-17 by Zahary Karadjov) no voice control on the page',
    },
    { description: 'side channel verified', completed: false },
  ],
  verification: [],
  outstandingTasks: [],
  implementationDetails: '',
};

const statusFile = {
  title: 'Test Project',
  document: { currentMilestone: 'M7' },
  milestones: [milestone],
} as unknown as StatusFile;

describe('deliverable rows in agent prompts', () => {
  it('marks a row addressed without being implemented with its status', () => {
    expect(formatDeliverableLines(milestone)).toBe(
      [
        '1. [x] driven against OpenAI',
        '2. [x] (finding) driven against Gemini',
        '3. [ ] side channel verified',
      ].join('\n'),
    );
  });

  it('shows the marked rows and the rule wherever an agent ticks rows', () => {
    const implementation = buildImplementationPrompt({
      taskPrompt: 'Drive the providers',
      milestone,
      statusFile,
      statusFilePath: '/tmp/status.org',
      iteration: 0,
    });
    expect(implementation).toContain('2. [x] (finding) driven against Gemini');
    expect(implementation).toContain(ADDRESSED_LINE_RULE);
    const context = buildContextSection({
      milestone,
      statusFile,
      implementationStatus: 'completed',
      iteration: 0,
    });
    expect(context).toContain('2. [x] (finding) driven against Gemini');
  });
});
