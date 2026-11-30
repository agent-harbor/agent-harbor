/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The operator's numbers (Fleet-Summary.md § The dialog → You) and the
 * near-practical-limit rule (Remedies.md § Near the practical limit).
 */

import { describe, expect, it } from 'vitest';

import type { OperatorAttention, OperatorHistory, RemedySummary } from '../lib/fleet-summary/model';
import {
  fmtCount,
  keepsFromLimit,
  practicalLimit,
  sumAttention,
  sumResponses,
} from '../lib/fleet-summary/operator-numbers';

const HOUR = 3_600_000;
const WEEK = 7 * 86_400_000;

describe('the operator numbers', () => {
  it('sum the attention and the answers over a window', () => {
    const att: OperatorAttention = {
      step_seconds: 3600,
      steps: [0, HOUR, 2 * HOUR].map(t => ({
        t,
        surfaces: [
          {
            surface: 'inbox',
            front_end: 'webui',
            active_seconds: 600,
            input_characters: { typed: 100, dictated: 20, pasted: 900 },
            words_spoken: 0,
            input_events: {},
            read_words_estimated: { viewport: 50, gaze: t === 0 ? 10 : null },
          },
        ],
      })),
    };
    // Pasting is not the operator's input.
    expect(sumAttention(att, HOUR, 3 * HOUR)).toEqual({
      activeSeconds: 1200,
      characters: 240,
      wordsRead: 100,
      gaze: false,
    });
    const history = {
      by_responder: [
        { t: 0, operator: 3, manager: 10, auto_answer: 2 },
        { t: HOUR, operator: 1, manager: 5, auto_answer: 0 },
      ],
    } as unknown as OperatorHistory;
    expect(sumResponses(history, 0, 2 * HOUR)).toEqual({ answers: 4, forYou: 17 });
    expect(fmtCount(12_400)).toBe('12k');
    expect(fmtCount(1240)).toBe('1.2k');
  });
});

describe('near the practical limit', () => {
  const base = {
    operatorBinds: true,
    answers: 6,
    forYou: 34,
    activeSeconds: 30 * 3600,
    spanMs: WEEK,
    remedies: [] as RemedySummary[],
  };
  const remedy = (action: string): RemedySummary => ({
    id: action,
    kind: action.split('.')[0] as RemedySummary['kind'],
    action,
    pool: 'any',
    summary: action,
    runs_inline: false,
    href: '/',
  });

  it('holds when the operator binds, most is resolved without them and they put in a full load', () => {
    const l = practicalLimit(base);
    expect(l.state).toBe('near-practical-limit');
    expect(l.share).toBeCloseTo(0.85);
    expect(l.healthyHours).toBe(25);
    expect(l.left).toEqual([]);
  });

  it('needs the reasonable remedies exhausted, else remedies are left, the away-hours one first', () => {
    const offered = [
      remedy('backlog.unblock'),
      remedy('operator.interview'),
      remedy('release.stop_rented'),
      remedy('operator.away_work'),
    ];
    const l = practicalLimit({ ...base, remedies: offered });
    expect(l.state).toBe('remedies-left');
    expect(l.left.map(r => r.action)).toEqual(['operator.away_work', 'operator.interview']);
    // Another capacity's remedy keeps the fleet from the limit too.
    expect(
      practicalLimit({ ...base, remedies: [remedy('inference.add_subscription')] }).state,
    ).toBe('remedies-left');
    // Answering faster and releasing waste are not remedies towards the limit.
    expect(
      practicalLimit({
        ...base,
        remedies: [remedy('backlog.unblock'), remedy('release.stop_rented')],
      }).state,
    ).toBe('near-practical-limit');
    // Remedies not read yet: the fourth condition is unproven.
    expect(practicalLimit({ ...base, remedies: null }).state).toBe('remedies-left');
    // Below the first three conditions the remedies do not matter.
    expect(practicalLimit({ ...base, forYou: 10, remedies: offered }).state).toBe('normal');
    expect(keepsFromLimit(remedy('compute.rent_managed'))).toBe(true);
  });

  it('does not hold when any condition fails', () => {
    expect(practicalLimit({ ...base, operatorBinds: false }).state).toBe('normal');
    expect(practicalLimit({ ...base, forYou: 10 }).state).toBe('normal');
    expect(practicalLimit({ ...base, activeSeconds: 10 * 3600 }).state).toBe('normal');
    // Too few answered items to say anything about the share.
    expect(practicalLimit({ ...base, answers: 1, forYou: 9 }).share).toBeNull();
    // The healthy load scales with the span.
    expect(practicalLimit({ ...base, spanMs: 86_400_000, activeSeconds: 4 * 3600 }).state).toBe(
      'near-practical-limit',
    );
  });
});
