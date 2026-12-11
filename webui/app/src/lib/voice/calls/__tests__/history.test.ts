/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call history's rows (WebUI-PRD.md WCALL-AREQ7): urgent calls apart from
 * call requests, newest first; the outcome, duration, decisions and verdict
 * in words; the "was this urgent?" mark asked once, only of an answered
 * urgent call that has ended unmarked. No mocks: the unit is a pure function.
 */

import { describe, expect, it } from 'vitest';
import type { VoiceCallRecord } from '@agent-harbor/rest-client';

import { callHistory, formatDuration, formatDurationWords } from '../history';

const base = (extra: Partial<VoiceCallRecord>): VoiceCallRecord => ({
  recordId: 'r',
  kind: 'urgent_call',
  title: 'A force-push to dev',
  rangAt: '2026-12-10T08:00:00Z',
  decisions: [],
  verdicts: [],
  transcript: [],
  ...extra,
});

describe('callHistory (WCALL-AREQ7)', () => {
  it('keeps urgent calls apart from call requests, each newest first', () => {
    const history = callHistory([
      base({ recordId: 'u-old', rangAt: '2026-12-09T08:00:00Z' }),
      base({ recordId: 'r-1', kind: 'call_request', rangAt: '2026-12-10T09:00:00Z' }),
      base({ recordId: 'u-new', rangAt: '2026-12-10T08:00:00Z' }),
    ]);
    expect(history.urgent.map(row => row.id)).toEqual(['u-new', 'u-old']);
    expect(history.requests.map(row => row.id)).toEqual(['r-1']);
  });

  it('gives an answered call its duration, decisions and last verdict, in words', () => {
    const [row] = callHistory([
      base({
        outcome: 'answered',
        answeredAt: '2026-12-10T08:00:10Z',
        endedAt: '2026-12-10T08:04:40Z',
        decisions: [{ option: 'stop' }, { option: 'tell' }],
        verdicts: [
          { n: 1, state: 'discarded' },
          { n: 2, state: 'delegated' },
        ],
        whyNow: 'It starts in ten minutes.',
        situation: 'A session is about to force-push dev.',
      }),
    ]).urgent;
    expect(row).toMatchObject({
      outcome: 'Answered',
      duration: '4:30',
      decisions: 2,
      verdict: 'Recorded as decided',
      detail: 'It starts in ten minutes.',
    });
  });

  it('shows a call request its situation, and a ringing or unanswered call no duration', () => {
    const history = callHistory([
      base({ recordId: 'q', kind: 'call_request', situation: 'Two branches are ready.' }),
      base({ recordId: 'u', outcome: 'unanswered', endedAt: '2026-12-10T08:00:45Z' }),
    ]);
    expect(history.requests[0]).toMatchObject({
      outcome: 'Ringing',
      detail: 'Two branches are ready.',
    });
    expect(history.urgent[0]).toMatchObject({ outcome: 'Unanswered', duration: undefined });
  });

  it('asks "was this urgent?" only of an answered urgent call that ended unmarked', () => {
    const ended = {
      outcome: 'answered' as const,
      answeredAt: '2026-12-10T08:00:10Z',
      endedAt: '2026-12-10T08:01:00Z',
    };
    const history = callHistory([
      base({ recordId: 'ask', ...ended }),
      base({ recordId: 'marked', ...ended, urgentMark: 'no' }),
      base({ recordId: 'in-call', outcome: 'answered', answeredAt: '2026-12-10T08:00:10Z' }),
      base({ recordId: 'declined', outcome: 'declined', endedAt: '2026-12-10T08:00:20Z' }),
      base({ recordId: 'request', kind: 'call_request', ...ended }),
    ]);
    const asked = [...history.urgent, ...history.requests]
      .filter(row => row.askMark)
      .map(row => row.id);
    expect(asked).toEqual(['ask']);
    expect(history.urgent.find(row => row.id === 'marked')?.mark).toBe('no');
  });
});

describe('formatDuration', () => {
  it('writes minutes and seconds, and hours from an hour', () => {
    expect(formatDuration(0)).toBe('0:00');
    expect(formatDuration(270_000)).toBe('4:30');
    expect(formatDuration(3_725_000)).toBe('1:02:05');
  });
});

describe('formatDurationWords', () => {
  it('says seconds, minutes and seconds, or hours and minutes', () => {
    expect(formatDurationWords(45_000)).toBe('45 s');
    expect(formatDurationWords(270_000)).toBe('4 min 30 s');
    expect(formatDurationWords(240_000)).toBe('4 min');
    expect(formatDurationWords(3_725_000)).toBe('1 h 2 min');
    expect(formatDurationWords(3_600_000)).toBe('1 h');
    expect(formatDurationWords(-5)).toBe('0 s');
  });
});
