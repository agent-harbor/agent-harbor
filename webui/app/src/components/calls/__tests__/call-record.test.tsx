/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A call after it ended (WebUI-PRD.md WCALL-AREQ7, "afterwards"): its facts,
 * its verdict with its state, confidence and text, its transcript's turns by
 * speaker, and its brief; an unanswered call says it has no transcript.
 * Mocks: the stand-in's records (stand-ins/calls.ts), as the stories use them.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen, within } from '@solidjs/testing-library';

import { STORY_CALL_RECORDS } from '~/stand-ins/calls';
import { CallRecord } from '../CallRecord';

afterEach(cleanup);

const byId = (id: string) => STORY_CALL_RECORDS.find(r => r.recordId === id)!;
const at = (date: Date) => date.toISOString().slice(0, 16);

describe('CallRecord (WCALL-AREQ7)', () => {
  it('shows an answered call: facts, verdict, transcript by speaker, and brief', () => {
    render(() => <CallRecord record={byId('urgent-answered')} formatTime={at} />);
    expect(screen.getByTestId('call-record-facts').textContent).toBe(
      '2026-12-10T09:40 · Answered · Duration 4:30 · on Firefox on Linux',
    );
    const verdict = screen.getByTestId('call-record-verdict');
    expect(verdict.textContent).toContain('Confirmed');
    expect(verdict.textContent).toContain('Hold the force-push');
    expect(within(verdict).getByTestId('call-record-confidence').textContent).toContain(
      'Low confidence · turns 1, 3',
    );
    const turns = screen.getAllByTestId('call-record-turn');
    expect(turns.map(t => t.dataset['role'])).toEqual(['assistant', 'user', 'assistant', 'user']);
    expect(turns[1]!.textContent).toContain('You');
    expect(turns[0]!.textContent).toContain('Harbor');
    expect(screen.getByTestId('call-record-brief').textContent).toContain('# Call brief');
  });

  it('says an unanswered call has no transcript, and shows no brief it does not have', () => {
    render(() => <CallRecord record={byId('request-unanswered')} />);
    expect(screen.getByTestId('call-record-transcript').textContent).toContain(
      'No transcript: the call was not answered.',
    );
    expect(screen.getByTestId('call-record-verdicts').textContent).toContain(
      'No verdict was written.',
    );
    expect(screen.queryByTestId('call-record-brief')).toBeNull();
  });
});
