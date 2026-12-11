/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The captured prompts are what the agents really showed: every text of each
 * stand-in event is on its captured frame, and every supported agent and kind
 * is either captured or listed as a gap (AQA-AREQ4; Agent-Prompt-Parity.md).
 */

import { describe, expect, it } from 'vitest';

import {
  CAPTURED_PROMPTS,
  PROMPT_FIXTURE_GAPS,
  PROMPT_PARITY_AGENTS,
  PROMPT_PARITY_KINDS,
} from '../agent-prompts';

/** The texts of an event a person reads, each of which must be on the frame. */
function texts(prompt: (typeof CAPTURED_PROMPTS)[number]): string[] {
  const { event } = prompt;
  const out = [event.prompt];
  if (event.title) out.push(event.title);
  if (event.detail) out.push(...event.detail.split('\n').filter(line => line.trim()));
  if (event.command) out.push(event.command);
  if (event.danger) out.push(event.danger.reason);
  for (const option of event.options) {
    out.push(option.label);
    if (option.description) out.push(option.description);
    if (option.preview) out.push(option.preview);
  }
  return out;
}

describe('captured agent prompts', () => {
  for (const prompt of CAPTURED_PROMPTS) {
    it(`${prompt.key}: every text is on ${prompt.fixture.path}`, () => {
      expect(prompt.fixture.screen.length).toBeGreaterThan(0);
      for (const text of texts(prompt)) expect(prompt.fixture.screen).toContain(text.trim());
    });

    it(`${prompt.key}: options are in the agent's order, with ids opt-1…`, () => {
      const { options } = prompt.event;
      expect(options.map(o => o.id)).toEqual(options.map((_, i) => `opt-${i + 1}`));
      const rows = options.map(o => prompt.fixture.screen.indexOf(o.label));
      expect(rows).toEqual([...rows].sort((a, b) => a - b));
    });

    if (prompt.event.step) {
      it(`${prompt.key}: the step is the agent's`, () => {
        const { index, count } = prompt.event.step!;
        expect(prompt.fixture.screen).toMatch(new RegExp(`${index}(/| of )${count}`));
      });
    }
  }

  it('the safety prompt names the option the agent takes by itself', () => {
    const safety = CAPTURED_PROMPTS.find(p => p.kind === 'safety')!;
    expect(safety.fixture.screen).toContain('automatically deny');
    const auto = safety.event.options.find(o => o.id === safety.event.autoAnswer?.optionId);
    expect(auto?.permission).toBe('reject_once');
  });

  it('every supported agent and kind is captured or a listed gap, once', () => {
    const cells = new Set<string>();
    for (const p of CAPTURED_PROMPTS) cells.add(`${p.agent}/${p.kind}`);
    for (const g of PROMPT_FIXTURE_GAPS) {
      expect(cells.has(`${g.agent}/${g.kind}`)).toBe(false);
      expect(g.reason.length).toBeGreaterThan(0);
      cells.add(`${g.agent}/${g.kind}`);
    }
    expect(cells.size).toBe(PROMPT_PARITY_AGENTS.length * PROMPT_PARITY_KINDS.length);
  });
});
