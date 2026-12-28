/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls/{id}` (WebUI-PRD.md WCALL-AREQ7): the page follows the call. Ringing
 * here, the ring full size; answered in this tab, the call panel (the
 * large-screen call with `?display=large`, WCALL-AREQ9); held on another
 * device, its state with no audio, read again until it ends; afterwards, its
 * record, whose verdict to confirm is answered there; an unknown id or an
 * unreachable hub says so. Opened from a ring's system notification
 * (`?answer=1`, WCALL-AREQ3), it answers once: the microphone first, the
 * answer only once it is granted, and a ring gone elsewhere left alone. Mocks: the page's
 * services stand-in over the calls stand-ins (stand-ins/calls.ts), since the
 * unit is the page; the shell's rings and the hub are tested elsewhere.
 */

import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import type { VoiceCallRecord } from '@agent-harbor/rest-client';

import {
  STORY_CALL_RECORDS,
  STORY_URGENT_RING,
  createStandInCallPageServices,
} from '../../../stand-ins/calls';
import { CallPageView } from '../CallPageView';
import { createCallPageVM } from '../call-page-vm';

afterEach(cleanup);

function show(
  id: string,
  options: Parameters<typeof createStandInCallPageServices>[0] = {},
  display?: string,
  answerOnOpen?: { done: () => void },
) {
  const history = createMemoryHistory();
  history.set({ value: `/calls/${id}` });
  render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route
          path="/calls/:id"
          component={() => (
            <CallPageView
              vm={createCallPageVM(createStandInCallPageServices(options), {
                id: () => id,
                display: () => display,
                answerOnOpen: () => answerOnOpen !== undefined,
                onAnswerOnOpenDone: answerOnOpen?.done,
              })}
            />
          )}
        />
      </MemoryRouter>
    </MetaProvider>
  ));
}

const page = () => screen.getByTestId('call-page');

describe('/calls/{id} (WCALL-AREQ7)', () => {
  it('shows a ring that rings here, full size', async () => {
    show(STORY_URGENT_RING.ringId, { rings: [STORY_URGENT_RING] });
    await waitFor(() => expect(page().dataset['state']).toBe('ringing'));
    expect(screen.getByTestId('call-page-ringing').textContent).toContain(STORY_URGENT_RING.title);
  });

  it('shows the call this tab answered in the call panel, or large with ?display=large', async () => {
    show(STORY_URGENT_RING.ringId, { answered: STORY_URGENT_RING });
    await waitFor(() => expect(page().dataset['state']).toBe('here'));
    expect(screen.getByTestId('call-page-here')).toBeTruthy();
    cleanup();
    show(STORY_URGENT_RING.ringId, { answered: STORY_URGENT_RING }, 'large');
    await waitFor(() => expect(screen.getByTestId('large-call')).toBeTruthy());
    // The call alone: over the shell, not inside its page.
    expect(screen.getByTestId('call-page-large').className).toContain('fixed inset-0');
  });

  it('shows a call held on another device with no audio, until its record says it ended', async () => {
    const { endedAt: _ended, ...live } = STORY_CALL_RECORDS.find(
      r => r.recordId === 'urgent-answered',
    )!;
    let records: VoiceCallRecord[] = [live];
    show('urgent-answered', { records: () => records, pollMs: 20 });
    await waitFor(() => expect(page().dataset['state']).toBe('elsewhere'));
    expect(screen.getByTestId('call-page-elsewhere').textContent).toContain(
      'In progress on Firefox on Linux. This device has no audio for it.',
    );
    records = STORY_CALL_RECORDS;
    await waitFor(() => expect(page().dataset['state']).toBe('ended'));
    expect(screen.getByTestId('call-record')).toBeTruthy();
  });

  it('shows an ended call as its record', async () => {
    show('request-unanswered');
    await waitFor(() => expect(page().dataset['state']).toBe('ended'));
    expect(screen.getByTestId('call-record-transcript').textContent).toContain('No transcript');
  });

  it("answers a verdict to confirm from the record, and shows the hub's new state", async () => {
    const answers: string[] = [];
    show('request-answered', { answers });
    await waitFor(() => expect(page().dataset['state']).toBe('ended'));
    fireEvent.click(screen.getByTestId('call-verdict-confirm'));
    await waitFor(() =>
      expect(screen.getByTestId('call-verdict-state').textContent).toBe('Confirmed'),
    );
    expect(answers).toEqual(['call-3 1 confirm']);
    expect(screen.queryByTestId('call-verdict-confirm')).toBeNull();
  });

  it('shows a refused answer and keeps the verdict to confirm', async () => {
    show('request-answered', { answerFails: true });
    await waitFor(() => expect(page().dataset['state']).toBe('ended'));
    fireEvent.click(screen.getByTestId('call-verdict-discard'));
    expect((await screen.findByTestId('call-verdict-error')).textContent).toBe(
      'Could not answer the verdict: no such call',
    );
    expect(screen.getByTestId('call-verdict-confirm')).toBeTruthy();
  });

  it('says so for an unknown call, and for a hub it cannot read', async () => {
    show('no-such-ring');
    expect(await screen.findByTestId('call-page-missing')).toBeTruthy();
    cleanup();
    show('urgent-answered', { listFails: true });
    expect(await screen.findByTestId('call-page-error')).toBeTruthy();
  });
});

describe("/calls/{id}?answer=1, from the ring's notification (WCALL-AREQ3)", () => {
  const live = () => {
    const { endedAt: _ended, ...record } = STORY_CALL_RECORDS.find(
      r => r.recordId === 'urgent-answered',
    )!;
    return record as VoiceCallRecord;
  };

  it('answers a ring that rings here once: the microphone first, then the answer', async () => {
    const log: string[] = [];
    let done = 0;
    show(STORY_URGENT_RING.ringId, { rings: [STORY_URGENT_RING], log }, undefined, {
      done: () => done++,
    });
    await waitFor(() =>
      expect(log).toEqual(['microphone', `respond ${STORY_URGENT_RING.ringId} answer`]),
    );
    expect(done).toBe(1);
  });

  it('leaves the ring ringing, with the blocked notice, when the microphone is denied', async () => {
    const log: string[] = [];
    show(
      STORY_URGENT_RING.ringId,
      { rings: [STORY_URGENT_RING], microphone: 'denied', log },
      undefined,
      { done: () => undefined },
    );
    await waitFor(() =>
      expect(screen.getByTestId('call-page-ringing').textContent).toContain(
        'The microphone is blocked in this browser.',
      ),
    );
    expect(log).toEqual(['microphone']);
    expect(page().dataset['state']).toBe('ringing');
  });

  it('asks for nothing when another device answered first, and says so', async () => {
    const log: string[] = [];
    let done = 0;
    show('urgent-answered', { records: () => [live()], log }, undefined, { done: () => done++ });
    expect((await screen.findByTestId('call-page-answer-note')).textContent).toBe(
      'Not answered here: another device answered this call first.',
    );
    expect(page().dataset['state']).toBe('elsewhere');
    expect(log).toEqual([]);
    expect(done).toBe(1);
  });

  it('asks for nothing when the call has ended, and says so', async () => {
    const log: string[] = [];
    show('urgent-answered', { log }, undefined, { done: () => undefined });
    expect((await screen.findByTestId('call-page-answer-note')).textContent).toBe(
      'Not answered here: this call has already ended.',
    );
    expect(log).toEqual([]);
  });

  it('never answers when the page was not opened to answer', async () => {
    const log: string[] = [];
    show(STORY_URGENT_RING.ringId, { rings: [STORY_URGENT_RING], log });
    await waitFor(() => expect(page().dataset['state']).toBe('ringing'));
    expect(log).toEqual([]);
    expect(screen.queryByTestId('call-page-answer-note')).toBeNull();
  });
});
