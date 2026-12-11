/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A verdict's sections, as the engine writes them (lib/voice/calls/
 * verdict-sections.ts). No mocks: verdict texts as the engine writes them.
 */

import { describe, expect, it } from 'vitest';

import { verdictSections } from '../verdict-sections';

const VERDICT = `# Verdict

## Question
Retry the fes-m13 landing, or hold the branch?

## Decision
Hold the branch until the test is fixed. (Option B: hold.)

## Reasoning
The same test failed twice.

## Conditions and follow-ups
The session files an issue on upload_dialog.spec.ts; the Manager tells the owner.

## Still open
Who owns the test.

## Confidence
High: turns 2 and 4.
`;

describe('verdictSections', () => {
  it('reads each section the engine writes', () => {
    expect(verdictSections(VERDICT)).toEqual({
      question: 'Retry the fes-m13 landing, or hold the branch?',
      decision: 'Hold the branch until the test is fixed. (Option B: hold.)',
      reasoning: 'The same test failed twice.',
      conditions:
        'The session files an issue on upload_dialog.spec.ts; the Manager tells the owner.',
      open: 'Who owns the test.',
      confidence: 'High: turns 2 and 4.',
    });
  });

  it('leaves out a section that is missing or empty, and reads any heading level', () => {
    expect(verdictSections('### decision\nStop it.\n## Still open\n\n## Other\nx')).toEqual({
      decision: 'Stop it.',
    });
  });

  it('a text without sections has none', () => {
    expect(verdictSections('Hold the branch.')).toEqual({});
  });
});
